//! Android glue.
//!
//! cpal's AAudio backend reaches Android's `AudioManager` through JNI and expects the process-wide
//! `ndk-context` (JavaVM + application `Context`) to be set, which a Flutter app does not do on its
//! own. `MainActivity` calls `initNative(applicationContext)` once at start-up.

use std::ffi::c_void;
use std::sync::Once;

use jni_sys::{jclass, jobject, JNIEnv, JavaVM, JNI_OK};

static INIT: Once = Once::new();

/// `dev.djx.djx.MainActivity.initNative(Context)`.
///
/// # Safety
/// Called by the JVM with a valid `JNIEnv` and a live `Context` reference.
#[no_mangle]
pub unsafe extern "system" fn Java_dev_djx_djx_MainActivity_initNative(
    env: *mut JNIEnv,
    _class: jclass,
    context: jobject,
) {
    if env.is_null() || context.is_null() {
        return;
    }
    INIT.call_once(|| {
        // SAFETY: `env` is the valid JNIEnv for this thread (guaranteed by the JVM).
        let iface = unsafe { &**env };
        let (Some(get_vm), Some(new_global_ref)) = (iface.GetJavaVM, iface.NewGlobalRef) else { return };
        let mut vm: *mut JavaVM = std::ptr::null_mut();
        // SAFETY: plain JNI calls on the current thread's env.
        unsafe {
            if get_vm(env, &mut vm) != JNI_OK || vm.is_null() {
                return;
            }
            // A global reference keeps the application Context valid for the process lifetime.
            let ctx = new_global_ref(env, context);
            if ctx.is_null() {
                return;
            }
            ndk_context::initialize_android_context(vm as *mut c_void, ctx as *mut c_void);
        }
    });
}
