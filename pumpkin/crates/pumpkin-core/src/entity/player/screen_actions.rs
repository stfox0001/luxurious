use std::collections::VecDeque;
use std::sync::{Mutex, PoisonError};

type Action<P> = Box<dyn FnOnce(&P) + Send>;

/// What a click or a closing screen causes outside the screen: dropped items, experience,
/// statistics. A plugin that is told about it may use the screen, so it has to wait until the
/// screen is no longer locked.
pub(super) struct ScreenActions<P>(Mutex<VecDeque<Action<P>>>);

impl<P> ScreenActions<P> {
    pub(super) const fn new() -> Self {
        Self(Mutex::new(VecDeque::new()))
    }

    pub(super) fn push(&self, action: impl FnOnce(&P) + Send + 'static) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push_back(Box::new(action));
    }

    fn next(&self) -> Option<Action<P>> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
    }

    /// Runs the actions in order. One of them may add others or call this again.
    pub(super) fn run(&self, player: &P) {
        while let Some(action) = self.next() {
            action(player);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Screen {
        locked: Mutex<Vec<u32>>,
        actions: ScreenActions<Self>,
    }

    #[test]
    fn actions_run_in_order_and_may_use_the_screen() {
        let screen = Screen {
            locked: Mutex::new(Vec::new()),
            actions: ScreenActions::new(),
        };
        let click = screen.locked.lock().unwrap();
        for number in [1, 2] {
            screen.actions.push(move |screen: &Screen| {
                screen.locked.try_lock().unwrap().push(number);
                if number == 1 {
                    // A plugin closes the screen, which causes and finishes more.
                    screen
                        .actions
                        .push(|screen: &Screen| screen.locked.try_lock().unwrap().push(3));
                    screen.actions.run(screen);
                }
            });
        }
        assert!(click.is_empty());
        drop(click);
        screen.actions.run(&screen);
        assert_eq!(*screen.locked.lock().unwrap(), [1, 2, 3]);
        assert!(screen.actions.next().is_none());
    }
}
