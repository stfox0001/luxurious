//! The Windows console of the executable: UTF-8, and a window that stays open after an error when
//! the server was started by a double click (its window would close with the message otherwise).
//! Both did a start script before.

#[cfg(not(windows))]
pub const fn prepare() {}
#[cfg(not(windows))]
pub const fn finished() {}

#[cfg(windows)]
pub use windows::{finished, prepare};

#[cfg(windows)]
mod windows {
    use std::{
        io::{IsTerminal, Write},
        sync::atomic::{AtomicBool, AtomicU32, Ordering},
        time::Duration,
    };

    use pumpkin_core::{CRASH_REPORT, SERVER_EXIT_CODE, SHOULD_STOP};

    const CP_UTF8: u32 = 65001;
    const STD_INPUT_HANDLE: u32 = -10_i32 as u32;
    const KEY_EVENT: u16 = 1;
    const VK_RETURN: u16 = 0x0D;

    /// `INPUT_RECORD` with the `KEY_EVENT_RECORD` of its union, the largest member.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct InputRecord {
        event_type: u16,
        key_down: i32,
        repeat_count: u16,
        virtual_key: u16,
        virtual_scan: u16,
        character: u16,
        control_keys: u32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetConsoleCP() -> u32;
        fn GetConsoleOutputCP() -> u32;
        fn SetConsoleCP(code_page: u32) -> i32;
        fn SetConsoleOutputCP(code_page: u32) -> i32;
        fn GetConsoleProcessList(processes: *mut u32, count: u32) -> u32;
        fn GetStdHandle(handle: u32) -> *mut std::ffi::c_void;
        fn FlushConsoleInputBuffer(console: *mut std::ffi::c_void) -> i32;
        fn ReadConsoleInputW(
            console: *mut std::ffi::c_void,
            records: *mut InputRecord,
            count: u32,
            read: *mut u32,
        ) -> i32;
        fn WriteConsoleInputW(
            console: *mut std::ffi::c_void,
            records: *const InputRecord,
            count: u32,
            written: *mut u32,
        ) -> i32;
    }

    unsafe extern "C" {
        fn atexit(callback: extern "C" fn()) -> i32;
    }

    /// The server has a console window of its own, so nobody sees it once the server ended.
    static OWN_WINDOW: AtomicBool = AtomicBool::new(false);
    /// The work of this start was done without an error.
    static FINISHED: AtomicBool = AtomicBool::new(false);
    static OLD_INPUT: AtomicU32 = AtomicU32::new(0);
    static OLD_OUTPUT: AtomicU32 = AtomicU32::new(0);

    /// Switches the console to UTF-8 and notes whether the window belongs to the server alone.
    /// Call it first in `main`, before another process joins the console.
    pub fn prepare() {
        let mut processes = [0; 2];
        // SAFETY: the list has room for the two entries it is said to have; the other functions
        // take plain values and fail without effect when there is no console.
        unsafe {
            OWN_WINDOW.store(
                GetConsoleProcessList(processes.as_mut_ptr(), 2) == 1
                    && std::io::stdin().is_terminal(),
                Ordering::Relaxed,
            );
            OLD_INPUT.store(GetConsoleCP(), Ordering::Relaxed);
            OLD_OUTPUT.store(GetConsoleOutputCP(), Ordering::Relaxed);
            SetConsoleCP(CP_UTF8);
            SetConsoleOutputCP(CP_UTF8);
            atexit(at_exit);
        }
    }

    /// The process is about to end as it should, not because of an error.
    pub fn finished() {
        FINISHED.store(true, Ordering::Relaxed);
    }

    /// Runs on every `exit`, wherever in the process it is called.
    extern "C" fn at_exit() {
        let stopped = SHOULD_STOP.load(Ordering::Acquire)
            && SERVER_EXIT_CODE.load(Ordering::Acquire) == 0
            && CRASH_REPORT.get().is_none();
        if OWN_WINDOW.load(Ordering::Relaxed) {
            if !stopped && !FINISHED.load(Ordering::Relaxed) {
                wait_for_enter();
            }
            return;
        }
        // The window goes on without the server: give it its code pages back.
        for (old, set) in [
            (
                &OLD_INPUT,
                SetConsoleCP as unsafe extern "system" fn(u32) -> i32,
            ),
            (&OLD_OUTPUT, SetConsoleOutputCP),
        ] {
            let old = old.load(Ordering::Relaxed);
            if old != 0 {
                // SAFETY: takes a plain value.
                unsafe { set(old) };
            }
        }
    }

    fn wait_for_enter() {
        let enter = InputRecord {
            event_type: KEY_EVENT,
            key_down: 1,
            repeat_count: 1,
            virtual_key: VK_RETURN,
            virtual_scan: 0x1C,
            character: VK_RETURN,
            control_keys: 0,
        };
        let mut count = 0;
        // SAFETY: the records are valid for the count of one that is passed with them, and every
        // call fails without effect on an invalid handle.
        unsafe {
            let input = GetStdHandle(STD_INPUT_HANDLE);
            // A command prompt that still reads the console gets this one and is out of the way.
            WriteConsoleInputW(input, &raw const enter, 1, &raw mut count);
            std::thread::sleep(Duration::from_millis(300));
            FlushConsoleInputBuffer(input);
            let _ = writeln!(
                std::io::stderr(),
                "\nThe server has ended with an error. Press Enter to close this window.\n伺服器因錯誤而結束，按 Enter 關閉視窗。"
            );
            let mut record = InputRecord::default();
            while ReadConsoleInputW(input, &raw mut record, 1, &raw mut count) != 0 {
                if record.event_type == KEY_EVENT
                    && record.key_down != 0
                    && record.virtual_key == VK_RETURN
                {
                    break;
                }
            }
        }
    }
}
