//! Finder "Open With", Dock open and native quit support.
//!
//! winit 0.30 owns the `NSApplication` delegate and its `ApplicationDelegate::get`
//! panics if the delegate is any other class, so winit's documented "set your
//! own delegate" recipe cannot be used, and winit itself does not forward
//! document-open Apple Events. What works: subclass winit's delegate class at
//! runtime, add the open and quit callbacks, and move the existing delegate
//! instance onto that subclass. Methods winit implements stay untouched.
//!
//! Paths are queued and the event loop is woken through an `EventLoopProxy`;
//! paths that arrive before the window exists are consumed at startup.

use std::path::PathBuf;

use winit::event_loop::EventLoopProxy;

use crate::editor::Wake;

/// Install the AppKit callbacks. Call after `EventLoop::new` (the delegate
/// exists by then) and on the main thread.
#[cfg(target_os = "macos")]
pub fn install(proxy: EventLoopProxy<Wake>) {
    imp::install(proxy);
}

#[cfg(not(target_os = "macos"))]
pub fn install(_proxy: EventLoopProxy<Wake>) {}

/// Drain the paths queued by the delegate (FIFO).
pub fn take_paths() -> Vec<PathBuf> {
    imp::take_paths()
}

#[cfg(target_os = "macos")]
pub use imp::reply_to_quit;

#[cfg(target_os = "macos")]
mod imp {
    use std::path::PathBuf;
    use std::sync::{Mutex, OnceLock};

    use objc2::ffi::object_setClass;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel};
    use objc2::sel;
    use objc2_app_kit::{NSApplication, NSApplicationTerminateReply, NSModalPanelRunLoopMode};
    use objc2_foundation::{MainThreadMarker, NSArray, NSRunLoop, NSRunLoopCommonModes, NSURL};
    use winit::event_loop::EventLoopProxy;

    use super::Wake;

    static PROXY: OnceLock<EventLoopProxy<Wake>> = OnceLock::new();
    static QUEUE: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

    /// Diagnostics only; normal launches stay quiet.
    fn trace(label: &str) {
        if crate::perf_enabled() {
            crate::mark(label);
        }
    }

    fn queue_urls(urls: &NSArray<NSURL>) {
        let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        for url in urls.iter() {
            if let Some(p) = url.path() {
                q.push(PathBuf::from(p.to_string()));
            }
        }
        drop(q);
        if let Some(proxy) = PROXY.get() {
            let _ = proxy.send_event(Wake::OpenPaths);
        }
    }

    /// `-application:openURLs:` added to winit's delegate subclass.
    ///
    /// Raw pointers keep the signature free of higher-ranked lifetimes, which
    /// `MethodImplementation` cannot express.
    extern "C" fn open_urls(
        _this: *mut AnyObject,
        _cmd: Sel,
        _app: *mut AnyObject,
        urls: *mut NSArray<NSURL>,
    ) {
        if urls.is_null() {
            return;
        }
        // SAFETY: AppKit passes a valid NSArray<NSURL> for the duration of the
        // call and we only read from it.
        queue_urls(unsafe { &*urls });
    }

    extern "C" fn show_settings(_this: *mut AnyObject, _cmd: Sel, _sender: *mut AnyObject) {
        if let Some(proxy) = PROXY.get() {
            let _ = proxy.send_event(Wake::ShowSettings);
        }
    }

    extern "C" fn should_terminate(
        _this: *mut AnyObject,
        _cmd: Sel,
        _app: *mut AnyObject,
    ) -> NSApplicationTerminateReply {
        if PROXY
            .get()
            .is_some_and(|proxy| proxy.send_event(Wake::QuitRequested).is_ok())
        {
            NSApplicationTerminateReply::TerminateLater
        } else {
            NSApplicationTerminateReply::TerminateCancel
        }
    }

    pub fn reply_to_quit(confirmed: bool) {
        let reply = block2::RcBlock::new(move || {
            let main = MainThreadMarker::new().unwrap();
            NSApplication::sharedApplication(main).replyToApplicationShouldTerminate(confirmed);
        });
        // Reply once winit has released its event handler. Approving the request
        // can synchronously call winit's applicationWillTerminate callback.
        // SAFETY: the block captures only a bool and runs on the main run loop.
        unsafe {
            let modes = NSArray::from_slice(&[NSRunLoopCommonModes, NSModalPanelRunLoopMode]);
            NSRunLoop::mainRunLoop().performInModes_block(&modes, &reply);
        }
    }

    /// Silences AppKit's "secure coding is not enabled for restorable state"
    /// warning; winit's delegate does not implement it.
    extern "C" fn supports_secure_restorable_state(
        _this: *mut AnyObject,
        _cmd: Sel,
        _app: *mut AnyObject,
    ) -> Bool {
        Bool::YES
    }

    pub fn install(proxy: EventLoopProxy<Wake>) {
        let _ = PROXY.set(proxy);
        let Some(mtm) = MainThreadMarker::new() else {
            return; // AppKit state lives on the main thread
        };
        // `delegate()` is typed by winit's objc2 version, so work in raw
        // pointers from here on.
        let app = NSApplication::sharedApplication(mtm);
        let Some(delegate) = app.delegate() else {
            trace("nib:open_urls not installed (no delegate)");
            return;
        };
        let ptr = Retained::as_ptr(&delegate) as *mut AnyObject;
        // SAFETY: the delegate is a live ObjC object for the process lifetime.
        let any: &AnyObject = unsafe { &*ptr };
        if any.class().responds_to(sel!(application:openURLs:)) {
            trace("nib:open_urls already installed");
            return;
        }
        let base: &AnyClass = any.class();
        let Some(mut builder) = ClassBuilder::new(c"NibOpenUrlsDelegate", base) else {
            return;
        };
        // SAFETY: these functions match the signatures of the AppKit delegate selectors.
        unsafe {
            builder.add_method::<AnyObject, _>(
                sel!(application:openURLs:),
                open_urls
                    as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, *mut NSArray<NSURL>),
            );
            builder.add_method::<AnyObject, _>(
                sel!(applicationShouldTerminate:),
                should_terminate
                    as extern "C" fn(
                        *mut AnyObject,
                        Sel,
                        *mut AnyObject,
                    ) -> NSApplicationTerminateReply,
            );
            builder.add_method::<AnyObject, _>(
                sel!(applicationSupportsSecureRestorableState:),
                supports_secure_restorable_state
                    as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject) -> Bool,
            );
            builder.add_method::<AnyObject, _>(
                sel!(nibShowSettings:),
                show_settings as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject),
            );
            builder.add_method::<AnyObject, _>(
                sel!(nibShowUpdateOptions:),
                crate::macos_update::show_update_options
                    as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject),
            );
        }
        let subclass = builder.register();
        // SAFETY: subclassing winit's delegate adds no ivars and overrides no
        // behaviour; the instance is only moved to the subclass we just built.
        unsafe {
            object_setClass(ptr, subclass);
        }
        trace("nib:open_urls installed");
    }

    pub fn take_paths() -> Vec<PathBuf> {
        std::mem::take(&mut *QUEUE.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use std::path::PathBuf;

    pub fn take_paths() -> Vec<PathBuf> {
        Vec::new()
    }
}
