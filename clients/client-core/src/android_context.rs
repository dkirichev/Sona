//! Android: the app's JavaVM and application context, for everything here and in the shell
//! that calls into Java.
//!
//! A slot of our own, not the `ndk-context` crate. That one is `tao`'s: it is filled when the
//! process creates its first activity, and filling it a second time aborts the process. We need
//! the context earlier, with no activity in sight (a service restarted by the system, a push, the
//! phone just booted), so ours is set by `SonaApp.onCreate` and `ndk-context` is left alone.
//! Neither crate depends on it any more, so that a call to it does not compile.

use std::ffi::c_void;
use std::sync::OnceLock;

#[derive(Clone, Copy)]
pub struct AndroidContext {
    vm: usize,
    context: usize,
}

impl AndroidContext {
    /// `JavaVM*`, for `jni::JavaVM::from_raw`.
    pub fn vm(self) -> *mut c_void {
        self.vm as *mut c_void
    }

    /// The application context, a global reference that lives as long as the process.
    pub fn context(self) -> *mut c_void {
        self.context as *mut c_void
    }
}

static CONTEXT: OnceLock<AndroidContext> = OnceLock::new();

/// Keeps the process's context. The first one stays: there is one application context in a
/// process, and somebody may be using it. False if there was one already.
///
/// # Safety
///
/// `vm` must be the process's `JavaVM` and `context` a global reference that is never deleted.
pub unsafe fn install(vm: *mut c_void, context: *mut c_void) -> bool {
    CONTEXT
        .set(AndroidContext {
            vm: vm as usize,
            context: context as usize,
        })
        .is_ok()
}

/// The context `SonaApp.onCreate` left, which runs before anything else of the app.
pub fn android_context() -> AndroidContext {
    *CONTEXT.get().expect("android context was not initialized")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_context_stays() {
        let (vm, app, later) = (
            0x10 as *mut c_void,
            0x20 as *mut c_void,
            0x30 as *mut c_void,
        );
        assert!(unsafe { install(vm, app) });
        // The activity comes with a context of its own; whoever holds the first keeps a valid one.
        assert!(!unsafe { install(vm, later) });
        assert_eq!(android_context().vm(), vm);
        assert_eq!(android_context().context(), app);
    }
}
