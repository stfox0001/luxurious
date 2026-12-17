use std::sync::OnceLock;

use jni::{Env, objects::JClass, refs::Global, strings::JNIStr};

pub static EVENT_FACTORY: BridgeClass = BridgeClass::new(jni::jni_str!(
    "org/patchbukkit/events/PatchBukkitEventFactory"
));
pub static CHANNEL_MANAGER: BridgeClass = BridgeClass::new(jni::jni_str!(
    "org/patchbukkit/network/VirtualChannelManager"
));
pub static COMMAND_BRIDGE: BridgeClass =
    BridgeClass::new(jni::jni_str!("org/patchbukkit/bootstrap/CommandBridge"));

/// A PatchBukkit class that is looked up once.
///
/// Looking it up by name on every call uses the class loader of the Java code below it on the
/// stack, which fails for an event that a plugin's own call into Pumpkin has fired.
pub struct BridgeClass {
    name: &'static JNIStr,
    class: OnceLock<Global<JClass<'static>>>,
}

impl BridgeClass {
    const fn new(name: &'static JNIStr) -> Self {
        Self {
            name,
            class: OnceLock::new(),
        }
    }

    pub fn get(&self, env: &mut Env) -> jni::errors::Result<&Global<JClass<'static>>> {
        if let Some(class) = self.class.get() {
            return Ok(class);
        }
        let class = env.find_class(self.name)?;
        let class = env.new_global_ref(class)?;
        Ok(self.class.get_or_init(|| class))
    }
}
