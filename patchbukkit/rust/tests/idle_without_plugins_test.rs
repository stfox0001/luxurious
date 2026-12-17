mod common;

use common::harness::{TestServerHarness, stage_patchbukkit_plugin};
use pumpkin::{PumpkinServer, data::VanillaData, plugin::loader::PluginLoader};
use pumpkin_config::{AdvancedConfiguration, BasicConfiguration};
use pumpkin_wasm_host::WasmPluginLoader;
use std::{fs, sync::Arc, time::Duration};

/// Whether a JVM library is loaded into this process.
#[cfg(windows)]
fn jvm_loaded() -> bool {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(name: *const u16) -> *mut std::ffi::c_void;
    }
    let name: Vec<u16> = "jvm.dll".encode_utf16().chain(Some(0)).collect();
    // SAFETY: `name` is a NUL-terminated UTF-16 string; the handle is only compared to null.
    !unsafe { GetModuleHandleW(name.as_ptr()) }.is_null()
}

#[cfg(not(windows))]
fn jvm_loaded() -> bool {
    fs::read_to_string("/proc/self/maps").is_ok_and(|maps| maps.contains("libjvm"))
}

fn thread_named_exists(prefix: &str) -> Option<bool> {
    #[cfg(target_os = "linux")]
    {
        let tasks = fs::read_dir("/proc/self/task").ok()?;
        Some(tasks.filter_map(Result::ok).any(|task| {
            fs::read_to_string(task.path().join("comm")).is_ok_and(|name| name.starts_with(prefix))
        }))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = prefix;
        None
    }
}

/// A server whose PatchBukkit plugin folder holds no jar: PatchBukkit loads and stays idle, no
/// JVM is started and Paper is not downloaded.
#[tokio::test(flavor = "multi_thread")]
async fn no_plugin_jar_starts_no_jvm() {
    let _ = tracing_subscriber::fmt().try_init();
    let temp_dir = tempfile::tempdir().expect("Failed to create tempdir");
    let prev_dir = std::env::current_dir().expect("Failed to get current dir");
    let test_plugins_dir = TestServerHarness::resolve_test_plugins_dir(&prev_dir);
    std::env::set_current_dir(temp_dir.path()).expect("Failed to set current dir");

    let plugins_dir = stage_patchbukkit_plugin(temp_dir.path(), &prev_dir, &test_plugins_dir, &[]);
    let data_base = plugins_dir.parent().expect("data folder").to_path_buf();
    // The staging links or creates the shared Paper cache; this test needs an empty one
    let paper_cache = data_base.join("cache").join("paper");
    let _ = fs::remove_file(&paper_cache);
    let _ = fs::remove_dir_all(&paper_cache);

    let basic_config = BasicConfiguration {
        default_level_name: "world".to_string(),
        ..Default::default()
    };
    let mut advanced_config = AdvancedConfiguration::default();
    advanced_config.networking.java.enabled = false;
    advanced_config.networking.bedrock.enabled = false;

    let wasm_loader = Arc::new(WasmPluginLoader::new(false));
    let native_wit_loader = Arc::new(wasm_loader.native_wit_loader());
    let plugin_loaders: Vec<Arc<dyn PluginLoader>> = vec![wasm_loader, native_wit_loader];
    let pumpkin_server = PumpkinServer::new(
        basic_config,
        advanced_config,
        VanillaData::load(),
        plugin_loaders,
        false,
    )
    .await
    .expect("Failed to create PumpkinServer");
    pumpkin_server.init_plugins().await;

    let manager = &pumpkin_server.server.plugin_manager;
    assert!(
        manager.is_plugin_active("patchbukkit"),
        "PatchBukkit itself loads without plugin jars"
    );
    // Long enough for the background initialization to have loaded the JVM, had it started
    tokio::time::sleep(Duration::from_secs(5)).await;

    assert!(!jvm_loaded(), "no JVM may be loaded without plugin jars");
    if let Some(worker) = thread_named_exists("patchbukkit-jvm") {
        assert!(!worker, "no JVM worker thread without plugin jars");
    }
    assert!(
        !paper_cache.exists() || fs::read_dir(&paper_cache).unwrap().next().is_none(),
        "Paper must not be downloaded without plugin jars"
    );
    assert!(
        !data_base.join("paper-runtime").exists(),
        "the headless Paper server must not be set up without plugin jars"
    );
    assert!(
        plugins_dir.is_dir(),
        "the plugin folder is there to be filled"
    );

    manager
        .unload_all_plugins()
        .await
        .expect("Failed to unload PatchBukkit");
    assert!(!jvm_loaded());
    let _ = std::env::set_current_dir(&prev_dir);
}
