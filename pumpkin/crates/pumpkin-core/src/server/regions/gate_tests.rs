//! Tests of the region gate and the main token's borrows (FINAL S4).

#![expect(clippy::unwrap_used, clippy::panic, reason = "tests")]

use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Barrier, Mutex,
        atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use rayon::prelude::*;

use super::{
    access::{par_min_len, par_or_serial, parallel_allowed_here},
    borrow::{MainToken, main_token, with_chain},
    gate::{
        BorrowError, ChainId, GateState, OwnershipChecks, RegionGate, admission_after_wait,
        admission_before_wait, admission_release, current_gate, element, in_element, parallel,
        safe_point, suspended, taker_id, with_ownership_checks,
    },
    regionizer::{RegionHolder, RegionId},
};

/// A stand-in for the plugin root admission: one chain at a time, reported to a [`MainToken`]
/// the way the runtime hook does.
struct TestMt {
    lock: Mutex<()>,
    token: Arc<MainToken>,
    next: AtomicU64,
}

impl TestMt {
    fn new() -> Self {
        Self {
            lock: Mutex::new(()),
            token: MainToken::new(),
            next: AtomicU64::new(1),
        }
    }

    /// Runs `f` as a root chain: leaves this thread's elements (as `block_on_dispatch` will),
    /// waits for MT, and releases every borrow before MT is handed on.
    fn chain<R>(&self, f: impl FnOnce(ChainId) -> R) -> R {
        struct Release<'a>(&'a MainToken, ChainId);
        impl Drop for Release<'_> {
            fn drop(&mut self) {
                self.0.release(self.1);
            }
        }
        suspended(|| {
            let _mt = self
                .lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let chain = self.next.fetch_add(1, Ordering::Relaxed);
            self.token.acquired(chain);
            let _release = Release(&self.token, chain);
            f(chain)
        })
    }
}

fn wait_until(timeout: Duration, condition: impl Fn() -> bool) -> bool {
    let start = Instant::now();
    while !condition() {
        if start.elapsed() > timeout {
            return false;
        }
        thread::sleep(Duration::from_millis(1));
    }
    true
}

fn gate(region: RegionId) -> Arc<RegionGate> {
    Arc::new(RegionGate::new(region))
}

#[test]
fn a_borrow_waits_for_in_flight_elements_and_pauses_new_ones() {
    let mt = Arc::new(TestMt::new());
    let gate = gate(1);
    let entered = Arc::new(AtomicBool::new(false));
    let finish_a = Arc::new(AtomicBool::new(false));
    let a_done = Arc::new(AtomicBool::new(false));
    let borrowed = Arc::new(AtomicBool::new(false));
    let release_b = Arc::new(AtomicBool::new(false));
    let c_ran = Arc::new(AtomicBool::new(false));

    let a = {
        let (gate, entered, finish_a, a_done) = (
            Arc::clone(&gate),
            Arc::clone(&entered),
            Arc::clone(&finish_a),
            Arc::clone(&a_done),
        );
        thread::spawn(move || {
            element(&gate, || {
                entered.store(true, Ordering::SeqCst);
                assert!(wait_until(Duration::from_secs(10), || finish_a.load(Ordering::SeqCst)));
                a_done.store(true, Ordering::SeqCst);
            });
        })
    };
    assert!(wait_until(Duration::from_secs(10), || entered.load(Ordering::SeqCst)));

    let b = {
        let (mt, gate, borrowed, release_b, a_done) = (
            Arc::clone(&mt),
            Arc::clone(&gate),
            Arc::clone(&borrowed),
            Arc::clone(&release_b),
            Arc::clone(&a_done),
        );
        thread::spawn(move || {
            mt.chain(|chain| {
                mt.token.borrow(chain, &gate).unwrap();
                assert!(
                    a_done.load(Ordering::SeqCst),
                    "borrowed before the element ended"
                );
                assert!(gate.is_lent_to(chain));
                borrowed.store(true, Ordering::SeqCst);
                assert!(wait_until(Duration::from_secs(10), || release_b.load(Ordering::SeqCst)));
            });
        })
    };
    assert!(wait_until(Duration::from_secs(10), || gate.state()
        == GateState::Draining));
    thread::sleep(Duration::from_millis(30));
    assert!(!borrowed.load(Ordering::SeqCst));

    let c = {
        let (gate, c_ran) = (Arc::clone(&gate), Arc::clone(&c_ran));
        thread::spawn(move || element(&gate, || c_ran.store(true, Ordering::SeqCst)))
    };
    thread::sleep(Duration::from_millis(30));
    assert!(
        !c_ran.load(Ordering::SeqCst),
        "an element started while draining"
    );

    finish_a.store(true, Ordering::SeqCst);
    assert!(wait_until(Duration::from_secs(10), || borrowed.load(Ordering::SeqCst)));
    thread::sleep(Duration::from_millis(30));
    assert!(
        !c_ran.load(Ordering::SeqCst),
        "an element started while lent"
    );
    assert_eq!(gate.state(), GateState::Lent);

    release_b.store(true, Ordering::SeqCst);
    a.join().unwrap();
    b.join().unwrap();
    c.join().unwrap();
    assert!(c_ran.load(Ordering::SeqCst));
    assert_eq!(gate.state(), GateState::Open);
    assert_eq!(gate.in_flight(), 0);
    assert_eq!(gate.stats().lends.load(Ordering::Relaxed), 1);
}

#[test]
fn nested_elements_do_not_wait_for_a_draining_gate() {
    let mt = Arc::new(TestMt::new());
    let gate = gate(2);
    let outer_in = Arc::new(AtomicBool::new(false));
    let worker = {
        let (gate, outer_in) = (Arc::clone(&gate), Arc::clone(&outer_in));
        thread::spawn(move || {
            element(&gate, || {
                outer_in.store(true, Ordering::SeqCst);
                assert!(wait_until(Duration::from_secs(10), || gate.state()
                    == GateState::Draining));
                // A stolen job of the same region: must not wait for the borrower, which waits
                // for this thread.
                let nested = element(&gate, || {
                    assert_eq!(gate.in_flight(), 2);
                    7
                });
                assert_eq!(nested, 7);
                assert_eq!(gate.in_flight(), 1);
            });
        })
    };
    assert!(wait_until(Duration::from_secs(10), || outer_in.load(Ordering::SeqCst)));
    mt.chain(|chain| {
        mt.token.borrow(chain, &gate).unwrap();
        assert_eq!(gate.in_flight(), 0);
    });
    worker.join().unwrap();
}

#[test]
fn suspended_leaves_and_rejoins_and_unwinding_keeps_counts() {
    let gate = gate(3);
    element(&gate, || {
        assert!(in_element());
        assert_eq!(gate.in_flight(), 1);
        suspended(|| {
            assert!(!in_element());
            assert_eq!(gate.in_flight(), 0);
        });
        parallel(|| assert_eq!(gate.in_flight(), 0));
        assert_eq!(gate.in_flight(), 1);
        assert!(Arc::ptr_eq(&current_gate().unwrap(), &gate));
    });
    assert!(!in_element());
    assert!(current_gate().is_none());

    let panicked = catch_unwind(AssertUnwindSafe(|| {
        element(&gate, || element(&gate, || suspended(|| panic!("boom"))));
    }));
    assert!(panicked.is_err());
    assert_eq!(gate.in_flight(), 0);
    assert!(!in_element());
    assert!(current_gate().is_none());
}

/// The X3 shape on one thread: a handler fired from an element of region R borrows R itself.
#[test]
fn a_handler_fired_from_an_element_can_borrow_its_own_region() {
    let mt = TestMt::new();
    let gate = gate(4);
    element(&gate, || {
        mt.chain(|chain| {
            mt.token.borrow(chain, &gate).unwrap();
            assert!(mt.token.holds(chain, 4));
            assert_eq!(mt.token.borrowed(chain), [4]);
        });
        assert_eq!(gate.state(), GateState::Open);
        assert_eq!(gate.in_flight(), 1);
    });
}

#[test]
fn safe_points_lend_the_region_mid_element() {
    let mt = Arc::new(TestMt::new());
    let gate = gate(5);
    let steps = Arc::new(AtomicU64::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let worker = {
        let (gate, steps, stop) = (Arc::clone(&gate), Arc::clone(&steps), Arc::clone(&stop));
        thread::spawn(move || {
            element(&gate, || {
                while !stop.load(Ordering::SeqCst) {
                    steps.fetch_add(1, Ordering::SeqCst);
                    safe_point();
                }
            });
        })
    };
    assert!(wait_until(Duration::from_secs(10), || steps
        .load(Ordering::SeqCst)
        > 100));
    mt.chain(|chain| {
        mt.token.borrow(chain, &gate).unwrap();
        let before = steps.load(Ordering::SeqCst);
        thread::sleep(Duration::from_millis(30));
        assert_eq!(
            steps.load(Ordering::SeqCst),
            before,
            "the element ran on while its region was lent"
        );
    });
    stop.store(true, Ordering::SeqCst);
    worker.join().unwrap();
}

#[test]
fn a_region_born_during_a_chain_is_lent_to_it() {
    let mt = Arc::new(TestMt::new());
    let ran = Arc::new(AtomicBool::new(false));
    let (gate_tx, gate_rx) = mpsc::channel::<Arc<RegionGate>>();
    let runner = {
        let ran = Arc::clone(&ran);
        thread::spawn(move || {
            let gate = gate_rx.recv().unwrap();
            element(&gate, || ran.store(true, Ordering::SeqCst));
        })
    };
    let born = mt.chain(|chain| {
        let born = mt.token.new_gate(9);
        assert!(born.is_lent_to(chain));
        assert!(mt.token.holds(chain, 9));
        gate_tx.send(Arc::clone(&born)).unwrap();
        thread::sleep(Duration::from_millis(30));
        assert!(
            !ran.load(Ordering::SeqCst),
            "a region born lent ticked mid-chain"
        );
        born
    });
    runner.join().unwrap();
    assert!(ran.load(Ordering::SeqCst));
    assert_eq!(born.state(), GateState::Open);
    // No chain: born open.
    assert_eq!(mt.token.new_gate(10).state(), GateState::Open);
}

#[test]
fn births_racing_chain_releases_never_stay_lent() {
    let mt = Arc::new(TestMt::new());
    let done = Arc::new(AtomicBool::new(false));
    let chains = {
        let (mt, done) = (Arc::clone(&mt), Arc::clone(&done));
        thread::spawn(move || {
            for _ in 0..10_000 {
                mt.chain(|_| std::hint::spin_loop());
            }
            done.store(true, Ordering::SeqCst);
        })
    };
    let mut born = Vec::new();
    let mut region = 0;
    while !done.load(Ordering::SeqCst) || born.len() < 1_000 {
        region += 1;
        born.push(mt.token.new_gate(region));
    }
    chains.join().unwrap();
    for gate in &born {
        assert_eq!(gate.state(), GateState::Open, "{gate:?} stayed lent");
    }
}

#[test]
fn try_borrow_never_waits() {
    let mt = Arc::new(TestMt::new());
    let gate = gate(11);
    let (inside_tx, inside_rx) = mpsc::channel();
    let (leave_tx, leave_rx) = mpsc::channel::<()>();
    let worker = {
        let gate = Arc::clone(&gate);
        thread::spawn(move || {
            element(&gate, || {
                inside_tx.send(()).unwrap();
                leave_rx.recv().unwrap();
            });
        })
    };
    inside_rx.recv().unwrap();
    mt.chain(|chain| {
        let started = Instant::now();
        assert_eq!(mt.token.try_borrow(chain, &gate), Ok(false));
        assert!(started.elapsed() < Duration::from_secs(1));
        assert_eq!(gate.state(), GateState::Open);
    });
    leave_tx.send(()).unwrap();
    worker.join().unwrap();
    // Elements that saw the short `Draining` state are woken again.
    element(&gate, || ());
    mt.chain(|chain| {
        assert_eq!(mt.token.try_borrow(chain, &gate), Ok(true));
        assert!(gate.is_lent_to(chain));
        let holds = mt.token.holder_proof(chain);
        assert!(proof_holds(&holds, 11));
        assert!(!proof_holds(&holds, 12));
    });
    assert_eq!(gate.state(), GateState::Open);
}

fn proof_holds<P: RegionHolder + ?Sized>(proof: &P, region: RegionId) -> bool {
    proof.holds(region)
}

#[test]
fn only_the_holder_borrows() {
    let mt = TestMt::new();
    let gate = gate(13);
    with_ownership_checks(OwnershipChecks::Off, || {
        assert_eq!(
            mt.token.borrow(42, &gate),
            Err(BorrowError::NotHolder {
                chain: 42,
                holder: 0
            })
        );
        mt.chain(|chain| {
            assert_eq!(
                mt.token.borrow(chain + 1, &gate),
                Err(BorrowError::NotHolder {
                    chain: chain + 1,
                    holder: chain
                })
            );
        });
    });
    assert_eq!(gate.state(), GateState::Open);
    let panicked = catch_unwind(AssertUnwindSafe(|| {
        with_ownership_checks(OwnershipChecks::Panic, || mt.token.borrow(42, &gate))
    }));
    assert!(panicked.is_err(), "only_holder_borrows must fire");
}

#[test]
fn an_element_on_a_chain_thread_is_reported() {
    let mt = TestMt::new();
    let gate = gate(14);
    let panicked = catch_unwind(AssertUnwindSafe(|| {
        with_ownership_checks(OwnershipChecks::Panic, || {
            mt.chain(|_| element(&gate, || ()));
        });
    }));
    assert!(panicked.is_err(), "no_mt_in_element must fire");
    assert_eq!(gate.in_flight(), 0);
    assert!(mt.token.holder().is_none());
}

#[test]
fn the_admission_safety_net_leaves_elements() {
    let gate = gate(15);
    with_ownership_checks(OwnershipChecks::Off, || {
        element(&gate, || {
            // Cancelled wait: the element is entered again.
            admission_before_wait(1);
            assert!(!in_element());
            assert_eq!(gate.in_flight(), 0);
            admission_after_wait(1, false);
            assert!(in_element());
            assert_eq!(gate.in_flight(), 1);
            // Admitted: the element is handed to the chain, uncounted while it runs...
            admission_before_wait(2);
            admission_after_wait(2, true);
            assert!(!in_element());
            assert_eq!(gate.in_flight(), 0);
            // ... paused around a wait inside the chain, still uncounted ...
            suspended(|| assert_eq!(gate.in_flight(), 0));
            assert!(!in_element());
            // ... and counted again when the chain ends.
            admission_release(2);
            assert!(in_element());
            assert_eq!(gate.in_flight(), 1);
            // A chain that ends while the thread waits in `suspended`: counted after the wait.
            admission_before_wait(4);
            admission_after_wait(4, true);
            suspended(|| {
                admission_release(4);
                assert_eq!(gate.in_flight(), 0, "counted while waiting");
            });
            assert_eq!(gate.in_flight(), 1);
            // An element that ends before its chain: nothing is counted at the chain's end.
            element(&gate, || {
                assert_eq!(gate.in_flight(), 2);
                admission_before_wait(5);
                admission_after_wait(5, true);
                assert_eq!(gate.in_flight(), 0);
            });
            admission_release(5);
            assert_eq!(gate.in_flight(), 1);
        });
    });
    assert_eq!(gate.in_flight(), 0);
    let panicked = catch_unwind(AssertUnwindSafe(|| {
        with_ownership_checks(OwnershipChecks::Panic, || {
            element(&gate, || admission_before_wait(3));
        });
    }));
    assert!(panicked.is_err(), "no_element_while_waiting must fire");
    assert_eq!(gate.in_flight(), 0);
    admission_after_wait(3, true);
    // `no_leaf_lock` at the MT wait (debug builds count leaf locks).
    if cfg!(debug_assertions) {
        let leaf = pumpkin_inventory::packet_lock::LeafMutex::new(());
        let panicked = catch_unwind(AssertUnwindSafe(|| {
            with_ownership_checks(OwnershipChecks::Panic, || {
                let _held = leaf.lock().unwrap();
                admission_before_wait(6);
            });
        }));
        assert!(panicked.is_err(), "no_leaf_lock must fire at the MT wait");
    }
}

/// Review S4 #1: an element handed to a chain by the admission safety net (checks off, as in
/// release builds) is counted again when the chain ends, whether the root drops on the admitting
/// thread or on another one, so a later chain's borrow waits for the rest of that element.
#[test]
fn admitted_elements_are_counted_again_when_the_chain_ends() {
    for (region, first, release_elsewhere) in [(60, 7_000, false), (61, 7_002, true)] {
        let token = MainToken::new();
        let gate = gate(region);
        let second: ChainId = first + 1;
        let (ended_tx, ended_rx) = mpsc::channel();
        let (go_tx, go_rx) = mpsc::channel::<()>();
        let done = Arc::new(AtomicBool::new(false));
        let worker = {
            let (token, gate, done) = (Arc::clone(&token), Arc::clone(&gate), Arc::clone(&done));
            thread::spawn(move || {
                with_ownership_checks(OwnershipChecks::Off, || {
                    element(&gate, || {
                        // A root taken inside the element, not wrapped in `suspended`.
                        admission_before_wait(first);
                        admission_after_wait(first, true);
                        token.acquired(first);
                        assert!(!in_element());
                        // The chain can borrow the element's own region.
                        token.borrow(first, &gate).unwrap();
                        if !release_elsewhere {
                            admission_release(first);
                            token.release(first);
                            assert_eq!(gate.in_flight(), 1);
                        }
                        ended_tx.send(()).unwrap();
                        go_rx.recv().unwrap();
                        assert!(in_element());
                        thread::sleep(Duration::from_millis(100));
                        done.store(true, Ordering::SeqCst);
                    });
                });
            })
        };
        ended_rx.recv().unwrap();
        if release_elsewhere {
            // The root drops on another thread.
            admission_release(first);
            token.release(first);
            assert_eq!(gate.in_flight(), 1, "counted again by the releasing thread");
        }
        go_tx.send(()).unwrap();
        token.acquired(second);
        token.borrow(second, &gate).unwrap();
        assert!(
            done.load(Ordering::SeqCst),
            "the next chain borrowed while the element still ran"
        );
        token.release(second);
        worker.join().unwrap();
        assert_eq!(gate.in_flight(), 0);
        assert_eq!(gate.state(), GateState::Open);
    }
}

/// Review S4 #2: entering a lent region inside an element of another region is a
/// `no_element_while_waiting` violation; with checks off the thread leaves its other element while
/// it waits, so a chain that borrows that region too does not deadlock.
#[test]
fn entering_a_lent_region_inside_another_element() {
    let mt = Arc::new(TestMt::new());
    let a = gate(62);
    let b = gate(63);
    mt.chain(|chain| {
        mt.token.borrow(chain, &b).unwrap();
        let reported = {
            let (a, b) = (Arc::clone(&a), Arc::clone(&b));
            thread::spawn(move || {
                catch_unwind(AssertUnwindSafe(|| {
                    with_ownership_checks(OwnershipChecks::Panic, || {
                        element(&a, || element(&b, || ()));
                    });
                }))
                .is_err()
            })
            .join()
            .unwrap()
        };
        assert!(reported, "no_element_while_waiting must fire");
        assert_eq!(a.in_flight(), 0);
    });

    let inside_a = Arc::new(AtomicBool::new(false));
    let (both_tx, both_rx) = mpsc::channel();
    let worker = mt.chain(|chain| {
        mt.token.borrow(chain, &b).unwrap();
        // B is lent before the worker tries it.
        let worker = {
            let (a, b, inside_a) = (Arc::clone(&a), Arc::clone(&b), Arc::clone(&inside_a));
            thread::spawn(move || {
                with_ownership_checks(OwnershipChecks::Off, || {
                    element(&a, || {
                        inside_a.store(true, Ordering::SeqCst);
                        element(&b, || {
                            both_tx.send((a.in_flight(), b.in_flight())).unwrap();
                        });
                        assert_eq!(a.in_flight(), 1);
                    });
                });
            })
        };
        assert!(wait_until(Duration::from_secs(10), || inside_a.load(Ordering::SeqCst)));
        // Without the fallback the worker would wait for B while counted in A: this borrow
        // would wait for it forever.
        assert!(wait_until(Duration::from_secs(10), || a.in_flight() == 0));
        mt.token.borrow(chain, &a).unwrap();
        assert!(a.is_lent_to(chain) && b.is_lent_to(chain));
        worker
    });
    assert_eq!(
        both_rx.recv_timeout(Duration::from_secs(10)).unwrap(),
        (1, 1)
    );
    worker.join().unwrap();
    assert_eq!((a.in_flight(), b.in_flight()), (0, 0));
}

/// Review S4 #3: takers (merges, the save cut) take regions without MT; a chain's borrow that
/// meets a taker waits for it instead of failing, and no two of them ever hold the region.
#[test]
fn takers_and_chain_borrows_never_fail_or_overlap() {
    let mt = Arc::new(TestMt::new());
    let gate = gate(64);
    let owner = Arc::new(AtomicU64::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let takes = Arc::new(AtomicUsize::new(0));
    let mut threads = Vec::new();
    for taker in 1..=2 {
        let (mt, gate, owner, stop, takes) = (
            Arc::clone(&mt),
            Arc::clone(&gate),
            Arc::clone(&owner),
            Arc::clone(&stop),
            Arc::clone(&takes),
        );
        threads.push(thread::spawn(move || {
            let id = taker_id(taker);
            while !stop.load(Ordering::SeqCst) {
                if mt.token.try_take(id, &gate) {
                    assert!(mt.token.holds(id, 64));
                    assert_eq!(
                        owner.compare_exchange(0, id, Ordering::SeqCst, Ordering::SeqCst),
                        Ok(0),
                        "taker overlaps"
                    );
                    std::hint::spin_loop();
                    owner.store(0, Ordering::SeqCst);
                    mt.token.end_take(id);
                    takes.fetch_add(1, Ordering::Relaxed);
                } else {
                    thread::yield_now();
                }
            }
        }));
    }
    let element_thread = {
        let (gate, owner, stop) = (Arc::clone(&gate), Arc::clone(&owner), Arc::clone(&stop));
        thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                element(&gate, || {
                    assert_eq!(owner.load(Ordering::SeqCst), 0, "element ran while held");
                });
            }
        })
    };
    threads.push(element_thread);
    let started = Instant::now();
    let mut rounds: u32 = 0;
    while rounds < 3_000
        || (takes.load(Ordering::Relaxed) == 0 && started.elapsed() < Duration::from_secs(20))
    {
        mt.chain(|chain| {
            if rounds.is_multiple_of(2) {
                mt.token.borrow(chain, &gate).unwrap();
            } else if !mt.token.try_borrow(chain, &gate).unwrap() {
                return;
            }
            assert_eq!(
                owner.compare_exchange(0, chain, Ordering::SeqCst, Ordering::SeqCst),
                Ok(0),
                "chain overlaps"
            );
            owner.store(0, Ordering::SeqCst);
        });
        rounds += 1;
    }
    stop.store(true, Ordering::SeqCst);
    for thread in threads {
        thread.join().unwrap();
    }
    assert!(takes.load(Ordering::Relaxed) > 0, "no take succeeded");
    assert_eq!(gate.state(), GateState::Open);
    assert_eq!(gate.lent_to(), None);
}

/// Review S4 #5: `no_mt_in_element` follows the chain of the running code (`with_chain`, or the
/// runtime's context through the chain probe), not the thread that was admitted.
#[test]
fn an_element_in_code_of_the_holding_chain_is_reported() {
    // The server's token: one test at a time (S8 tests use it too).
    let _serial = crate::server::regions::roots::test_roots::MAIN_TOKEN_TESTS.blocking_lock();
    let chain: ChainId = 9_001;
    let gate = gate(65);
    let admitted = thread::spawn(move || main_token().acquired(chain));
    admitted.join().unwrap();
    let panicked = catch_unwind(AssertUnwindSafe(|| {
        with_ownership_checks(OwnershipChecks::Panic, || {
            with_chain(chain, || element(&gate, || ()));
        });
    }));
    // Other code on this thread is not the chain's.
    with_ownership_checks(OwnershipChecks::Panic, || element(&gate, || ()));
    main_token().release(chain);
    assert!(panicked.is_err(), "no_mt_in_element must fire");
    assert_eq!(gate.in_flight(), 0);
}

/// Todo item 7 / AR X3: a plugin handler fired from one parallel group teleports an item entity
/// (copying its NBT, then discarding it) while a hopper in another group of the same region
/// drains that entity. Without the gate (today, `global` mode) the items exist twice; with the
/// gate the handler's chain borrows its own region, so the other group waits.
fn x3_item_total(gated: bool) -> u32 {
    const STACK: u32 = 64;
    let mt = TestMt::new();
    let gate = gate(20);
    let item_entity = Mutex::new(Some(STACK));
    let in_hoppers = AtomicU32::new(0);
    let nether_copies = Mutex::new(Vec::new());
    let handler_started = AtomicBool::new(false);
    let drained_meanwhile = AtomicBool::new(false);

    // The handler of `InventoryMoveItemEvent` fired by hopper H1.
    let handler = || {
        // `change_world`: write the entity's NBT ...
        let copy = *item_entity.lock().unwrap();
        handler_started.store(true, Ordering::SeqCst);
        // ... (time passes: other groups tick) ...
        wait_until(Duration::from_millis(300), || {
            drained_meanwhile.load(Ordering::SeqCst)
        });
        // ... discard it and load the copy in the Nether.
        *item_entity.lock().unwrap() = None;
        if let Some(count) = copy {
            nether_copies.lock().unwrap().push(count);
        }
    };
    let fire = || {
        if gated {
            // `block_on_dispatch` in region mode: leave the element, take MT, borrow lazily.
            suspended(|| {
                mt.chain(|chain| {
                    mt.token.borrow(chain, &gate).unwrap();
                    handler();
                });
            });
        } else {
            handler();
        }
    };
    let hopper_h2 = || {
        let mut entity = item_entity.lock().unwrap();
        if let Some(count) = entity.as_mut()
            && *count > 0
        {
            *count -= 1;
            in_hoppers.fetch_add(1, Ordering::SeqCst);
            drained_meanwhile.store(true, Ordering::SeqCst);
        }
    };
    let as_element = |work: &(dyn Fn() + Sync)| {
        if gated {
            element(&gate, work);
        } else {
            work();
        }
    };

    // Two groups far apart, as `run_in_regions` builds them: group 0 is hopper H1, group 1 the
    // ticks of hopper H2.
    let groups: Vec<Vec<usize>> = vec![vec![0], (1..=64).collect()];
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(4)
        .build()
        .unwrap();
    pool.install(|| {
        groups.par_iter().with_max_len(1).for_each(|group| {
            for &item in group {
                if item == 0 {
                    as_element(&fire);
                } else {
                    assert!(wait_until(Duration::from_secs(10), || handler_started
                        .load(Ordering::SeqCst)));
                    as_element(&hopper_h2);
                }
            }
        });
    });

    let left = item_entity.lock().unwrap().unwrap_or(0);
    let copies: u32 = nether_copies.lock().unwrap().iter().sum();
    left + in_hoppers.load(Ordering::SeqCst) + copies
}

#[test]
fn x3_handler_race_duplicates_items_without_the_gate() {
    let total = x3_item_total(false);
    assert!(
        total > 64,
        "the X3 race did not reproduce: {total} items (expected a duplicate)"
    );
}

#[test]
fn x3_the_gate_makes_the_handler_borrow_its_origin_region() {
    for _ in 0..5 {
        assert_eq!(x3_item_total(true), 64, "items were duplicated or lost");
    }
}

/// Fails the test if `progress` does not move for `stall` while `done` is false.
fn watch_progress(progress: &AtomicU64, done: &AtomicBool, stall: Duration) {
    let mut last = progress.load(Ordering::SeqCst);
    let mut since = Instant::now();
    while !done.load(Ordering::SeqCst) {
        thread::sleep(Duration::from_millis(20));
        let now = progress.load(Ordering::SeqCst);
        if now == last {
            assert!(
                since.elapsed() < stall,
                "no progress for {stall:?}: deadlock (progress {now})"
            );
        } else {
            last = now;
            since = Instant::now();
        }
    }
}

/// FINAL S4 deadlock detector: reader threads in elements fire events (root chains that borrow
/// their own region) while another root chain keeps borrowing the region. 10^4 iterations; the
/// 10 s stall detector must never trip.
#[test]
fn readers_firing_events_while_a_root_borrows_never_deadlock() {
    const READERS: usize = 4;
    const ITERATIONS: u64 = 10_000;
    let mt = Arc::new(TestMt::new());
    let gate = gate(30);
    let progress = Arc::new(AtomicU64::new(0));
    let done = Arc::new(AtomicBool::new(false));
    let inside = Arc::new(AtomicI64::new(0));
    let lent = Arc::new(AtomicBool::new(false));

    let mut threads = Vec::new();
    for reader in 0..READERS {
        let (mt, gate, progress, inside, lent) = (
            Arc::clone(&mt),
            Arc::clone(&gate),
            Arc::clone(&progress),
            Arc::clone(&inside),
            Arc::clone(&lent),
        );
        threads.push(thread::spawn(move || {
            for i in 0..ITERATIONS / READERS as u64 {
                element(&gate, || {
                    inside.fetch_add(1, Ordering::SeqCst);
                    assert!(!lent.load(Ordering::SeqCst), "element ran while lent");
                    inside.fetch_sub(1, Ordering::SeqCst);
                    if (i + reader as u64).is_multiple_of(4) {
                        suspended(|| {
                            mt.chain(|chain| {
                                mt.token.borrow(chain, &gate).unwrap();
                                lent.store(true, Ordering::SeqCst);
                                assert_eq!(inside.load(Ordering::SeqCst), 0);
                                lent.store(false, Ordering::SeqCst);
                            });
                        });
                    }
                    inside.fetch_add(1, Ordering::SeqCst);
                    assert!(!lent.load(Ordering::SeqCst), "element resumed while lent");
                    inside.fetch_sub(1, Ordering::SeqCst);
                });
                progress.fetch_add(1, Ordering::SeqCst);
            }
        }));
    }
    let root = {
        let (mt, gate, progress, done, inside, lent) = (
            Arc::clone(&mt),
            Arc::clone(&gate),
            Arc::clone(&progress),
            Arc::clone(&done),
            Arc::clone(&inside),
            Arc::clone(&lent),
        );
        thread::spawn(move || {
            while !done.load(Ordering::SeqCst) {
                mt.chain(|chain| {
                    mt.token.borrow(chain, &gate).unwrap();
                    lent.store(true, Ordering::SeqCst);
                    assert_eq!(inside.load(Ordering::SeqCst), 0);
                    lent.store(false, Ordering::SeqCst);
                });
                progress.fetch_add(1, Ordering::SeqCst);
            }
        })
    };
    let all_done = Arc::new(AtomicBool::new(false));
    let watcher = {
        let (progress, all_done) = (Arc::clone(&progress), Arc::clone(&all_done));
        thread::spawn(move || watch_progress(&progress, &all_done, Duration::from_secs(10)))
    };
    for thread in threads {
        thread.join().unwrap();
    }
    done.store(true, Ordering::SeqCst);
    root.join().unwrap();
    all_done.store(true, Ordering::SeqCst);
    watcher.join().unwrap();
    assert_eq!(gate.state(), GateState::Open);
    assert_eq!(gate.in_flight(), 0);
}

/// The FINAL S4 model scenario as a stress test (`loom` is not a dependency of this workspace;
/// [`exhaustive_gate_model`] checks the gate protocol itself on all interleavings): 3 regions,
/// each a driver in a parallel phase with 2 pool workers in elements, one of which fires events
/// (MT wait); 2 chains borrowing lazily in opposite orders; merges by `try_borrow`; a region
/// born while a chain holds MT.
#[test]
#[expect(clippy::too_many_lines, reason = "one scenario with all its threads")]
fn three_regions_two_chains_merges_and_births() {
    const ROUNDS: u64 = 300;
    let mt = Arc::new(TestMt::new());
    let gates: Arc<Vec<_>> = Arc::new((0..3).map(|region| gate(40 + region)).collect());
    let inside: Arc<Vec<_>> = Arc::new((0..3).map(|_| AtomicI64::new(0)).collect());
    let lent_by: Arc<Vec<_>> = Arc::new((0..3).map(|_| AtomicU64::new(0)).collect());
    let progress = Arc::new(AtomicU64::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let merges = Arc::new(AtomicUsize::new(0));

    let work = |inside: &AtomicI64, lent_by: &AtomicU64| {
        inside.fetch_add(1, Ordering::SeqCst);
        assert_eq!(lent_by.load(Ordering::SeqCst), 0, "element ran while lent");
        std::hint::spin_loop();
        inside.fetch_sub(1, Ordering::SeqCst);
    };
    let borrow_and_check = |mt: &TestMt,
                            gates: &[Arc<RegionGate>],
                            inside: &[AtomicI64],
                            lent_by: &[AtomicU64],
                            chain: ChainId,
                            region: usize| {
        mt.token.borrow(chain, &gates[region]).unwrap();
        lent_by[region].store(chain, Ordering::SeqCst);
        assert_eq!(
            inside[region].load(Ordering::SeqCst),
            0,
            "borrowed mid-element"
        );
    };
    let unlend_all = |lent_by: &[AtomicU64], chain: ChainId| {
        for lent in lent_by {
            let _ = lent.compare_exchange(chain, 0, Ordering::SeqCst, Ordering::SeqCst);
        }
    };

    let mut threads = Vec::new();
    for region in 0..3 {
        let (mt, gates, inside, lent_by, progress) = (
            Arc::clone(&mt),
            Arc::clone(&gates),
            Arc::clone(&inside),
            Arc::clone(&lent_by),
            Arc::clone(&progress),
        );
        threads.push(thread::spawn(move || {
            let pool = rayon::ThreadPoolBuilder::new()
                .num_threads(2)
                .build()
                .unwrap();
            for round in 0..ROUNDS {
                // Driver: serial element, then the parallel phase outside it.
                element(&gates[region], || {
                    work(&inside[region], &lent_by[region]);
                    parallel(|| {
                        pool.install(|| {
                            (0..2u64).into_par_iter().for_each(|worker| {
                                element(&gates[region], || {
                                    work(&inside[region], &lent_by[region]);
                                    if worker == 0 && round % 3 == 0 {
                                        // An event: the handler borrows its origin region
                                        // and, every other time, a neighbour.
                                        mt.chain(|chain| {
                                            borrow_and_check(
                                                &mt, &gates, &inside, &lent_by, chain, region,
                                            );
                                            if round % 2 == 0 {
                                                borrow_and_check(
                                                    &mt,
                                                    &gates,
                                                    &inside,
                                                    &lent_by,
                                                    chain,
                                                    (region + 1) % 3,
                                                );
                                            }
                                            unlend_all(&lent_by, chain);
                                        });
                                    }
                                    work(&inside[region], &lent_by[region]);
                                });
                            });
                        });
                    });
                    safe_point();
                    work(&inside[region], &lent_by[region]);
                });
                progress.fetch_add(1, Ordering::SeqCst);
            }
        }));
    }
    for order in [[0, 1, 2], [2, 1, 0]] {
        let (mt, gates, inside, lent_by, progress, stop) = (
            Arc::clone(&mt),
            Arc::clone(&gates),
            Arc::clone(&inside),
            Arc::clone(&lent_by),
            Arc::clone(&progress),
            Arc::clone(&stop),
        );
        threads.push(thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                mt.chain(|chain| {
                    for region in order {
                        borrow_and_check(&mt, &gates, &inside, &lent_by, chain, region);
                    }
                    unlend_all(&lent_by, chain);
                });
                progress.fetch_add(1, Ordering::SeqCst);
            }
        }));
    }
    // Merges never wait: they take both partners only when that is free.
    let merger = {
        let (mt, gates, inside, lent_by, merges, stop) = (
            Arc::clone(&mt),
            Arc::clone(&gates),
            Arc::clone(&inside),
            Arc::clone(&lent_by),
            Arc::clone(&merges),
            Arc::clone(&stop),
        );
        thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                mt.chain(|chain| {
                    let started = Instant::now();
                    let a = mt.token.try_borrow(chain, &gates[0]).unwrap();
                    let b = mt.token.try_borrow(chain, &gates[1]).unwrap();
                    assert!(
                        started.elapsed() < Duration::from_secs(1),
                        "try_borrow waited"
                    );
                    if a && b {
                        for region in [0, 1] {
                            lent_by[region].store(chain, Ordering::SeqCst);
                            assert_eq!(inside[region].load(Ordering::SeqCst), 0);
                        }
                        assert!(
                            mt.token.holder_proof(chain)(40) && mt.token.holder_proof(chain)(41)
                        );
                        merges.fetch_add(1, Ordering::SeqCst);
                    }
                    unlend_all(&lent_by, chain);
                });
                thread::yield_now();
            }
        })
    };
    threads.push(merger);
    // A region born while a chain holds MT does not run before the chain ends.
    let births = {
        let (mt, stop) = (Arc::clone(&mt), Arc::clone(&stop));
        thread::spawn(move || {
            let mut region = 100;
            while !stop.load(Ordering::SeqCst) {
                region += 1;
                let born = mt.chain(|chain| {
                    let born = mt.token.new_gate(region);
                    assert!(born.is_lent_to(chain));
                    born
                });
                assert_eq!(born.state(), GateState::Open);
                element(&born, || ());
            }
        })
    };
    threads.push(births);

    let watch_done = Arc::new(AtomicBool::new(false));
    let watcher = {
        let (progress, watch_done) = (Arc::clone(&progress), Arc::clone(&watch_done));
        thread::spawn(move || watch_progress(&progress, &watch_done, Duration::from_secs(10)))
    };
    let drivers: Vec<_> = threads.drain(..3).collect();
    for driver in drivers {
        driver.join().unwrap();
    }
    stop.store(true, Ordering::SeqCst);
    for thread in threads {
        thread.join().unwrap();
    }
    watch_done.store(true, Ordering::SeqCst);
    watcher.join().unwrap();
    for gate in gates.iter() {
        assert_eq!(gate.state(), GateState::Open);
        assert_eq!(gate.in_flight(), 0);
    }
}

/// B1 (lend watchdog hang in the join/quit storm): an element never waits in a rayon join (the
/// R2 policy of `par_or_serial`; the real work-stealing cycle is
/// [`a_stolen_turn_never_waits_at_the_gate_under_an_elements_join`]).
///
/// The real cycle (thread dump of the stress run): a player's tick element on a region pool
/// worker encodes its chunks with `par_or_serial`; the join hands the second half to another
/// worker, which, waiting in its own nested join, steals the next player's turn of the same
/// region. That turn is not counted yet and waits at the gate, because a join/quit chain drains
/// the region; the chain waits for the first element, whose join waits for the turn. Here the
/// "turn" is the second item: it waits until the chain drains the region and enters an element of
/// it. Old code: the item runs on the other pool worker and blocks at the gate, the drain never
/// ends (the test fails after its timeout). Now the element runs the loop serially on its own
/// thread, where the item's element is nested and needs no wait.
#[test]
fn an_element_never_waits_in_a_rayon_join_for_a_turn_that_waits_at_its_gate() {
    let mt = Arc::new(TestMt::new());
    let gate = gate(91);
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(2)
        .build()
        .unwrap();
    let inside = Arc::new(AtomicBool::new(false));
    let second_started = Arc::new(AtomicBool::new(false));
    let (done_tx, done_rx) = mpsc::channel();
    let (job_gate, job_inside, job_second) = (
        Arc::clone(&gate),
        Arc::clone(&inside),
        Arc::clone(&second_started),
    );
    pool.spawn(move || {
        let (gate, inside, second_started) = (job_gate, job_inside, job_second);
        // No assertion in the pool job (a panic there aborts the process): results go back.
        let out = element(&gate, || {
            let rules = (parallel_allowed_here(), par_min_len());
            let threads = par_or_serial(&[0usize, 1], |&item| {
                let drained = if item == 0 {
                    inside.store(true, Ordering::SeqCst);
                    let drained = wait_until(Duration::from_secs(10), || {
                        gate.state() == GateState::Draining
                    });
                    // Give a thief time to take the second item (old code: it does). A serial
                    // loop runs the second item only after this one: no wait then.
                    if parallel_allowed_here() {
                        wait_until(Duration::from_secs(1), || {
                            second_started.load(Ordering::SeqCst)
                        });
                    }
                    drained
                } else {
                    second_started.store(true, Ordering::SeqCst);
                    let drained = wait_until(Duration::from_secs(10), || {
                        gate.state() == GateState::Draining
                    });
                    // Another player's turn of the same region.
                    element(&gate, || ());
                    drained
                };
                (thread::current().id(), drained)
            });
            // Suspended (the parallel phases' way): pool loops are allowed again.
            let free = suspended(parallel_allowed_here);
            (rules, threads, thread::current().id(), free)
        });
        let _ = done_tx.send(out);
    });
    assert!(wait_until(Duration::from_secs(10), || inside.load(Ordering::SeqCst)));
    let (drained_tx, drained_rx) = mpsc::channel();
    {
        let (mt, gate) = (Arc::clone(&mt), Arc::clone(&gate));
        thread::spawn(move || {
            mt.chain(|chain| {
                mt.token.borrow(chain, &gate).unwrap();
                let _ = drained_tx.send(gate.is_lent_to(chain));
            });
        })
    };
    let lent = drained_rx
        .recv_timeout(Duration::from_secs(20))
        .expect("deadlock: the chain's drain waits for an element stuck in a rayon join");
    assert!(lent);
    let (rules, threads, holder, free) = done_rx
        .recv_timeout(Duration::from_secs(20))
        .expect("the element ends after the chain");
    assert_eq!(
        threads
            .iter()
            .map(|&(thread, _)| thread)
            .collect::<Vec<_>>(),
        [holder, holder],
        "both items ran on the element's thread"
    );
    // Both items run while the chain drains the region (it waits for their element).
    assert!(
        threads.iter().all(|&(_, drained)| drained),
        "the items saw the chain drain the region"
    );
    assert_eq!(
        rules,
        (false, usize::MAX),
        "R2: no rayon join in an element"
    );
    assert!(free, "outside the element pool loops are allowed again");
    assert!(wait_until(Duration::from_secs(10), || gate.state() == GateState::Open));
    assert_eq!(gate.in_flight(), 0);
}

/// B1, the real cycle (thread dump of the stress run), step by step on a two-worker pool.
///
/// Worker A runs a player's turn (a counted element) whose chunk encoding is a `par_or_serial`
/// over two halves; no encoding item touches a gate. In the old code worker B takes the second
/// half, which splits again; A, waiting in its join for that half, takes B's inner half; B,
/// waiting in its own join for it, takes the next job of the pool: another player's turn of the
/// same region, which is not counted yet and waits at the gate because a main-token chain drains
/// the region. The chain waits for A's element, A's join for B's half, B's half for the turn
/// under it on B's stack, the turn for the chain: the drain never ends (the test fails after its
/// timeout), and every later chain hangs too. Now the encoding inside the element runs serially
/// on A, the turn waits at the gate on B outside any join, the drain ends with A's element, and
/// the chain and the next one complete.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one scripted scenario with all its steps"
)]
fn a_stolen_turn_never_waits_at_the_gate_under_an_elements_join() {
    #[derive(Default)]
    struct Steps {
        inside: AtomicBool,
        second_half_started: AtomicBool,
        inner_first_done: AtomicBool,
        inner_second_started: AtomicBool,
        turn_started: AtomicBool,
        chain_done: AtomicBool,
    }
    let wait = Duration::from_secs(10);
    let mt = Arc::new(TestMt::new());
    let gate = gate(92);
    let pool = Arc::new(
        rayon::ThreadPoolBuilder::new()
            .num_threads(2)
            .build()
            .unwrap(),
    );
    let steps = Arc::new(Steps::default());
    let (holder_tx, holder_rx) = mpsc::channel();
    let (job_gate, job_steps) = (Arc::clone(&gate), Arc::clone(&steps));
    pool.spawn(move || {
        let (gate, steps) = (job_gate, job_steps);
        // No assertion in pool jobs (a panic there aborts the process): results go back.
        let out = element(&gate, || {
            steps.inside.store(true, Ordering::SeqCst);
            let allowed = parallel_allowed_here();
            // The encoding: pure work, no gate. Each half reports whether its waits held.
            let halves = par_or_serial(&[0usize, 1], |&half| {
                if half == 0 {
                    // Old code: let the idle worker take the second half first.
                    !parallel_allowed_here()
                        || wait_until(wait, || steps.second_half_started.load(Ordering::SeqCst))
                } else {
                    steps.second_half_started.store(true, Ordering::SeqCst);
                    par_or_serial(&[0usize, 1], |&part| {
                        if part == 0 {
                            // Old code: on B, until A (waiting in its join) took part 1.
                            let ok = !parallel_allowed_here()
                                || wait_until(wait, || {
                                    steps.inner_second_started.load(Ordering::SeqCst)
                                });
                            steps.inner_first_done.store(true, Ordering::SeqCst);
                            ok
                        } else {
                            steps.inner_second_started.store(true, Ordering::SeqCst);
                            // Until the next turn is queued and taken.
                            wait_until(wait, || steps.turn_started.load(Ordering::SeqCst))
                        }
                    })
                    .into_iter()
                    .all(|ok| ok)
                }
            });
            (allowed, halves)
        });
        let _ = holder_tx.send(out);
    });
    assert!(wait_until(wait, || steps.inside.load(Ordering::SeqCst)));
    assert!(wait_until(wait, || {
        steps.inner_first_done.load(Ordering::SeqCst)
            && steps.inner_second_started.load(Ordering::SeqCst)
    }));
    // The next player's turn of the same region, queued now (the old code's B takes it while it
    // waits in its join).
    let (turn_tx, turn_rx) = mpsc::channel();
    let (job_gate, job_steps) = (Arc::clone(&gate), Arc::clone(&steps));
    pool.spawn(move || {
        let (gate, steps) = (job_gate, job_steps);
        steps.turn_started.store(true, Ordering::SeqCst);
        // Enter while the chain drains the region (it never stops draining in the old code).
        wait_until(Duration::from_secs(20), || {
            gate.state() == GateState::Draining || steps.chain_done.load(Ordering::SeqCst)
        });
        element(&gate, || ());
        let _ = turn_tx.send(thread::current().id());
    });
    assert!(wait_until(wait, || steps
        .turn_started
        .load(Ordering::SeqCst)));
    let borrow_in_chain = |mt: &Arc<TestMt>, gate: &Arc<RegionGate>| {
        let (lent_tx, lent_rx) = mpsc::channel();
        let (mt, gate) = (Arc::clone(mt), Arc::clone(gate));
        thread::spawn(move || {
            mt.chain(|chain| {
                mt.token.borrow(chain, &gate).unwrap();
                let _ = lent_tx.send(gate.is_lent_to(chain));
            });
        });
        lent_rx
    };
    let lent = borrow_in_chain(&mt, &gate)
        .recv_timeout(Duration::from_secs(15))
        .expect("deadlock: the chain's drain waits for an element whose join waits for a turn at the gate");
    assert!(lent);
    steps.chain_done.store(true, Ordering::SeqCst);
    let (allowed, halves) = holder_rx.recv_timeout(wait).expect("the element ends");
    assert!(!allowed, "R2: no rayon join in an element");
    assert_eq!(
        halves,
        [true, true],
        "every step of the encoding happened as scripted"
    );
    turn_rx
        .recv_timeout(wait)
        .expect("the turn runs after the chain");
    // A following main-token chain is not stuck behind the first.
    let lent = borrow_in_chain(&mt, &gate)
        .recv_timeout(wait)
        .expect("the next chain borrows the region");
    assert!(lent);
    assert!(wait_until(wait, || gate.state() == GateState::Open));
    assert_eq!(gate.in_flight(), 0);
}

/// R2/R4 guard: code calls rayon's adapters directly only at the sites listed here, each of which
/// runs outside region elements and chains or keeps its loop serial there (`par_min_len`,
/// `parallel_allowed_here`). Anything else uses `par_or_serial`, so a new loop inside an element
/// (B1) cannot hand a half to a worker that steals a turn waiting at a gate. A new site: make it
/// follow R2/R4, then count it here.
#[test]
fn direct_rayon_calls_stay_at_the_reviewed_sites() {
    const PATTERNS: [&str; 14] = [
        ".par_iter(",
        ".par_iter_mut(",
        ".into_par_iter(",
        ".par_chunks(",
        ".par_chunks_mut(",
        ".par_bridge(",
        ".par_sort",
        ".par_extend(",
        ".par_drain(",
        "rayon::join(",
        "rayon::scope(",
        "rayon::in_place_scope(",
        "rayon::spawn(",
        // `World::par_player_turns` is a `par_iter` over players: each caller counts as a site.
        ".par_player_turns(",
    ];
    // (file under `src/`, lines with a direct call)
    const REVIEWED: [(&str, usize); 8] = [
        // Compiles serially unless outside every pool and chain.
        ("data/datapack/function_library.rs", 1),
        // `rayon::spawn`: the caller never waits for it.
        ("net/bedrock/nethernet/peer.rs", 2),
        // G: players and worlds, no element.
        ("server/mod.rs", 3),
        // `par_or_serial` itself.
        ("server/regions/access.rs", 1),
        // Inside `scope.parallel`, with `par_min_len`.
        ("world/entity_tracker.rs", 5),
        // Driver loops inside `scope.parallel` and `par_player_turns` itself; the inhabited-time
        // loop with `par_min_len`.
        ("world/mod.rs", 9),
        ("world/region_tick.rs", 5),
        ("world/tick_regions.rs", 1),
    ];
    fn visit(dir: &std::path::Path, root: &std::path::Path, found: &mut Vec<(String, usize)>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                visit(&path, root, found);
                continue;
            }
            let is_rust = path.extension().is_some_and(|extension| extension == "rs");
            let is_tests = path
                .file_stem()
                .is_some_and(|stem| stem.to_string_lossy().ends_with("_tests"));
            if !is_rust || is_tests {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            let lines = text
                .lines()
                .map(str::trim_start)
                .filter(|line| !line.starts_with("//"))
                .filter(|line| PATTERNS.iter().any(|pattern| line.contains(pattern)))
                .count();
            if lines != 0 {
                let relative = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                found.push((relative, lines));
            }
        }
    }
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut found = Vec::new();
    visit(&root, &root, &mut found);
    found.sort();
    let mut reviewed: Vec<(String, usize)> = REVIEWED
        .iter()
        .map(|&(file, lines)| (file.to_owned(), lines))
        .collect();
    reviewed.sort();
    assert_eq!(
        found, reviewed,
        "direct rayon calls changed: inside a region element use `par_or_serial` (R2, B1)"
    );
}

#[test]
fn borrow_all_drains_regions_together() {
    let mt = Arc::new(TestMt::new());
    let gates: Vec<_> = (0..3).map(|region| gate(50 + region)).collect();
    let barrier = Arc::new(Barrier::new(4));
    let mut workers = Vec::new();
    for gate in &gates {
        let (gate, barrier) = (Arc::clone(gate), Arc::clone(&barrier));
        workers.push(thread::spawn(move || {
            element(&gate, || {
                barrier.wait();
                // All three elements end only once every gate is draining.
                assert!(wait_until(Duration::from_secs(10), || gate.state()
                    == GateState::Draining));
                thread::sleep(Duration::from_millis(300));
            });
        }));
    }
    barrier.wait();
    let started = Instant::now();
    mt.chain(|chain| {
        mt.token.borrow_all(chain, &gates).unwrap();
        assert_eq!(mt.token.borrowed(chain), [50, 51, 52]);
    });
    // Waits overlap: about one element (300 ms), not three (900 ms).
    assert!(started.elapsed() < Duration::from_millis(600));
    for worker in workers {
        worker.join().unwrap();
    }
}

/// An exhaustive model check of the gate protocol (`enter`, `exit`, `start_drain`,
/// `finish_drain`, `try_lend` with its rollback, `release`), mirroring `gate.rs`, with
/// sequentially consistent atomics, the park mutex and both condition variables: 2 element
/// threads × 2 elements against 1 borrower × 2 borrows and 1 taker × 2 `try_lend`s, starting from
/// an open gate or from a gate born lent to the borrower. Every interleaving is explored.
/// Checked: no element runs while the borrower or the taker holds the gate, the two never hold it
/// together, `lend` names whoever moves the gate, and no reachable state is stuck.
///
/// Simplifications: `in_flight()` reads all slots in one step (the real sum reads them one by
/// one; an element counted after its slot was read sees the non-open state and backs off), and
/// `try_lend`'s park-mutex stamp after `Lent` is left out (it changes no state the protocol
/// reads). Not modelled: nested and multi-gate elements, `suspended`/rejoin, the admission safety
/// net and births racing releases (stress-tested in this file).
mod model {
    use std::collections::HashSet;

    const OPEN: u8 = 0;
    const DRAINING: u8 = 1;
    const LENT: u8 = 2;
    const FREE: u8 = u8::MAX;
    const DONE: u8 = 99;
    const ELEMENTS: usize = 2;
    const BORROWER: usize = ELEMENTS;
    const TAKER: usize = ELEMENTS + 1;
    const THREADS: usize = ELEMENTS + 2;
    /// `lend` values.
    const NONE: u8 = 0;
    const BY_BORROWER: u8 = 1;
    const BY_TAKER: u8 = 2;
    /// `waiting` values: the condition variable a thread waits on.
    const NOT_WAITING: u8 = 0;
    const OPEN_CV: u8 = 1;
    const DRAINED_CV: u8 = 2;

    #[derive(Clone, Hash, PartialEq, Eq)]
    struct State {
        slots: [u8; ELEMENTS],
        gate: u8,
        lend: u8,
        mutex: u8,
        pc: [u8; THREADS],
        waiting: [u8; THREADS],
        rounds: [u8; THREADS],
    }

    pub struct Outcome {
        pub states: usize,
        pub violation: Option<String>,
    }

    /// `exit_notifies = false` is a broken protocol (exit forgets to wake the borrower); the
    /// checker must find its deadlock. `born_lent`: the gate starts lent to the borrower.
    pub fn check(rounds: u8, exit_notifies: bool, born_lent: bool) -> Outcome {
        let mut start = State {
            slots: [0; ELEMENTS],
            gate: OPEN,
            lend: NONE,
            mutex: FREE,
            pc: [0; THREADS],
            waiting: [NOT_WAITING; THREADS],
            rounds: [0; THREADS],
        };
        if born_lent {
            start.gate = LENT;
            start.lend = BY_BORROWER;
            start.pc[BORROWER] = 6;
        }
        let mut seen = HashSet::new();
        let mut stack = vec![start];
        while let Some(state) = stack.pop() {
            if !seen.insert(state.clone()) {
                continue;
            }
            if let Some(problem) = invariant(&state) {
                return Outcome {
                    states: seen.len(),
                    violation: Some(problem),
                };
            }
            let mut any = false;
            for thread in 0..THREADS {
                if let Some(next) = step(&state, thread, rounds, exit_notifies) {
                    any = true;
                    stack.push(next);
                }
            }
            if !any && state.pc.iter().any(|&pc| pc != DONE) {
                return Outcome {
                    states: seen.len(),
                    violation: Some(format!(
                        "stuck: pc {:?} gate {} lend {}",
                        state.pc, state.gate, state.lend
                    )),
                };
            }
        }
        Outcome {
            states: seen.len(),
            violation: None,
        }
    }

    fn invariant(state: &State) -> Option<String> {
        let borrower = state.pc[BORROWER];
        let taker = state.pc[TAKER];
        let borrower_holds = matches!(borrower, 4..=8);
        let taker_holds = matches!(taker, 3..=6);
        let element_inside = state.pc[..ELEMENTS].iter().any(|&pc| pc == 10 || pc == 11);
        if (borrower_holds || taker_holds) && element_inside {
            return Some(format!("element ran while lent: pc {:?}", state.pc));
        }
        if borrower_holds && taker_holds {
            return Some(format!("borrower and taker both hold: pc {:?}", state.pc));
        }
        let borrower_owns = matches!(borrower, 1..=8 | 30 | 41);
        let taker_owns = matches!(taker, 1..=6 | 10..=11);
        if (borrower_owns && state.lend != BY_BORROWER) || (taker_owns && state.lend != BY_TAKER) {
            return Some(format!(
                "lend {} does not name its owner: pc {:?}",
                state.lend, state.pc
            ));
        }
        None
    }

    fn lock(state: &mut State, thread: usize, next: u8) -> bool {
        if state.mutex != FREE {
            return false;
        }
        state.mutex = u8::try_from(thread).unwrap_or(FREE);
        state.pc[thread] = next;
        true
    }

    fn notify(state: &mut State, cv: u8) {
        for waiting in &mut state.waiting {
            if *waiting == cv {
                *waiting = NOT_WAITING;
            }
        }
    }

    fn end_round(state: &mut State, thread: usize, rounds: u8) {
        state.rounds[thread] += 1;
        state.pc[thread] = if state.rounds[thread] < rounds {
            0
        } else {
            DONE
        };
    }

    fn drained(state: &State) -> bool {
        state.slots.iter().all(|&n| n == 0)
    }

    fn step(state: &State, thread: usize, rounds: u8, exit_notifies: bool) -> Option<State> {
        let mut s = state.clone();
        if s.pc[thread] == DONE {
            return None;
        }
        let ok = match thread {
            BORROWER => borrower(&mut s, rounds),
            TAKER => taker(&mut s, rounds),
            _ => element(&mut s, thread, rounds, exit_notifies),
        };
        ok.then_some(s)
    }

    fn borrower(s: &mut State, rounds: u8) -> bool {
        let thread = BORROWER;
        match s.pc[thread] {
            // `start_drain`: CAS lend 0 -> chain ...
            0 => {
                if s.lend == NONE {
                    s.lend = BY_BORROWER;
                    s.pc[thread] = 41;
                } else {
                    s.pc[thread] = 40;
                }
            }
            // ... then `Draining`.
            41 => {
                s.gate = DRAINING;
                s.pc[thread] = 1;
            }
            // CAS failed: re-read `lend` under the park mutex, wait for the taker.
            40 => return lock(s, thread, 42),
            42 => {
                s.mutex = FREE;
                if s.lend == NONE {
                    s.pc[thread] = 0;
                } else {
                    s.waiting[thread] = OPEN_CV;
                    s.pc[thread] = 43;
                }
            }
            43 => return s.waiting[thread] == NOT_WAITING && lock(s, thread, 42),
            // `finish_drain`
            1 => return lock(s, thread, 2),
            2 => s.pc[thread] = if drained(s) { 4 } else { 3 },
            3 => {
                s.mutex = FREE;
                s.waiting[thread] = DRAINED_CV;
                s.pc[thread] = 30;
            }
            30 => return s.waiting[thread] == NOT_WAITING && lock(s, thread, 2),
            4 => {
                s.gate = LENT;
                s.pc[thread] = 5;
            }
            5 => {
                s.mutex = FREE;
                s.pc[thread] = 6;
            }
            // The chain works on the region.
            6 => s.pc[thread] = 7,
            // `release`: `Open`, then `lend = 0`, notify, under the mutex.
            7 => return lock(s, thread, 8),
            8 => {
                s.gate = OPEN;
                s.pc[thread] = 81;
            }
            81 => {
                s.lend = NONE;
                notify(s, OPEN_CV);
                s.pc[thread] = 9;
            }
            9 => {
                s.mutex = FREE;
                end_round(s, thread, rounds);
            }
            pc => panic!("borrower pc {pc}"),
        }
        true
    }

    fn taker(s: &mut State, rounds: u8) -> bool {
        let thread = TAKER;
        match s.pc[thread] {
            // `try_lend`: CAS lend 0 -> taker, or give up.
            0 => {
                if s.lend == NONE {
                    s.lend = BY_TAKER;
                    s.pc[thread] = 1;
                } else {
                    end_round(s, thread, rounds);
                }
            }
            1 => {
                s.gate = DRAINING;
                s.pc[thread] = 2;
            }
            2 => s.pc[thread] = if drained(s) { 3 } else { 10 },
            3 => {
                s.gate = LENT;
                s.pc[thread] = 4;
            }
            // The merge works on the region.
            4 => s.pc[thread] = 5,
            // `end_take` = `release`.
            5 => return lock(s, thread, 6),
            6 => {
                s.gate = OPEN;
                s.pc[thread] = 7;
            }
            7 => {
                s.lend = NONE;
                notify(s, OPEN_CV);
                s.pc[thread] = 8;
            }
            8 | 13 => {
                s.mutex = FREE;
                end_round(s, thread, rounds);
            }
            // Rollback: an element is in flight.
            10 => return lock(s, thread, 11),
            11 => {
                s.gate = OPEN;
                s.pc[thread] = 12;
            }
            12 => {
                s.lend = NONE;
                notify(s, OPEN_CV);
                s.pc[thread] = 13;
            }
            pc => panic!("taker pc {pc}"),
        }
        true
    }

    fn element(s: &mut State, thread: usize, rounds: u8, exit_notifies: bool) -> bool {
        match s.pc[thread] {
            // `try_enter_at`
            0 => {
                s.slots[thread] += 1;
                s.pc[thread] = 1;
            }
            1 => s.pc[thread] = if s.gate == OPEN { 10 } else { 2 },
            2 => {
                s.slots[thread] -= 1;
                s.pc[thread] = 3;
            }
            // `wake_drainer`
            3 => return lock(s, thread, 4),
            4 => {
                notify(s, DRAINED_CV);
                s.pc[thread] = 5;
            }
            5 => {
                s.mutex = FREE;
                s.pc[thread] = 6;
            }
            // `wait_open`
            6 => return lock(s, thread, 7),
            7 => s.pc[thread] = if s.gate == OPEN { 9 } else { 8 },
            8 => {
                s.mutex = FREE;
                s.waiting[thread] = OPEN_CV;
                s.pc[thread] = 80;
            }
            80 => return s.waiting[thread] == NOT_WAITING && lock(s, thread, 7),
            9 => {
                s.mutex = FREE;
                s.pc[thread] = 0;
            }
            // Inside the element.
            10 => s.pc[thread] = 11,
            // `exit`
            11 => {
                s.slots[thread] -= 1;
                s.pc[thread] = 12;
            }
            12 => {
                if s.gate != OPEN && exit_notifies {
                    s.pc[thread] = 13;
                } else {
                    end_round(s, thread, rounds);
                }
            }
            13 => return lock(s, thread, 14),
            14 => {
                notify(s, DRAINED_CV);
                s.pc[thread] = 15;
            }
            15 => {
                s.mutex = FREE;
                end_round(s, thread, rounds);
            }
            pc => panic!("element pc {pc}"),
        }
        true
    }
}

#[test]
fn exhaustive_gate_model() {
    for born_lent in [false, true] {
        let started = Instant::now();
        let outcome = model::check(2, true, born_lent);
        assert!(
            outcome.violation.is_none(),
            "gate model (born lent {born_lent}): {:?} after {} states",
            outcome.violation,
            outcome.states
        );
        assert!(
            outcome.states > 1_000,
            "the model explored only {} states",
            outcome.states
        );
        assert!(
            started.elapsed() < Duration::from_secs(120),
            "gate model (born lent {born_lent}) took {:?}",
            started.elapsed()
        );
    }

    // The checker finds the lost wakeup of a broken exit.
    let broken = model::check(2, false, false);
    assert!(
        broken
            .violation
            .as_deref()
            .is_some_and(|problem| problem.starts_with("stuck")),
        "the model missed a known deadlock"
    );
}
