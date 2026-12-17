//! Issue 3593: a plugin method could not use tokio, since the server polls its future outside of
//! the plugin's runtime.
#![allow(clippy::unwrap_used)]

use std::{
    pin::Pin,
    sync::Arc,
    task::{Context, Poll, Wake, Waker},
    time::Duration,
};

/// The part of the server's crate that the macros name.
mod pumpkin {
    pub mod plugin {
        use std::pin::Pin;

        pub type PluginFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
        pub const PLUGIN_API_VERSION: u32 = 0;

        pub struct PluginMetadata {
            pub name: String,
            pub version: String,
            pub authors: Vec<String>,
            pub description: String,
            pub dependencies: Vec<String>,
            pub permissions: Vec<String>,
        }

        pub trait Plugin {
            fn on_load(&mut self, value: u32) -> PluginFuture<'_, Result<u32, String>>;
        }
    }
}

use pumpkin_api_macros::{plugin_impl, plugin_method};

#[plugin_method]
async fn on_load(&mut self, mut value: u32) -> Result<u32, String> {
    value += 1;
    tokio::time::sleep(Duration::from_millis(5)).await;
    let spawned = tokio::spawn(async move { value + 1 });
    self.loaded = true;
    spawned.await.map_err(|error| error.to_string())
}

#[plugin_impl]
pub struct TestPlugin {
    loaded: bool,
}

impl TestPlugin {
    const fn new() -> Self {
        Self { loaded: false }
    }
}

struct Unpark(std::thread::Thread);

impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

/// Polls on a thread without a tokio runtime.
fn run<T>(mut future: Pin<Box<dyn Future<Output = T> + Send + '_>>) -> T {
    let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
    loop {
        if let Poll::Ready(value) = future.as_mut().poll(&mut Context::from_waker(&waker)) {
            return value;
        }
        std::thread::park();
    }
}

#[test]
fn a_plugin_method_runs_in_the_runtime_of_the_plugin() {
    use pumpkin::plugin::Plugin;

    let mut test_plugin = TestPlugin::new();
    assert_eq!(run(test_plugin.on_load(1)), Ok(3));
    assert!(test_plugin.loaded);
    assert_eq!(run(plugin().on_load(2)), Ok(4));
}
