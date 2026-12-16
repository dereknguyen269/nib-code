//! Installs Sparkle's standard update UI in updater-enabled macOS bundles.

use std::cell::OnceCell;
use std::ptr;

use objc2::msg_send;
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2::sel;
use objc2_app_kit::NSApplication;
use objc2_foundation::{MainThreadMarker, NSString};

thread_local! {
    // NSMenuItem does not retain its target. Keep the controller for the app's lifetime.
    static CONTROLLER: OnceCell<Option<Retained<AnyObject>>> = const { OnceCell::new() };
}

pub(crate) fn install() {
    if let Some(main) = MainThreadMarker::new() {
        CONTROLLER.with(|controller| {
            controller.get_or_init(|| install_menu_item(main));
        });
    }
}

fn install_menu_item(main: MainThreadMarker) -> Option<Retained<AnyObject>> {
    let executable = std::env::current_exe().ok()?;
    let macos = executable.parent()?;
    let contents = macos.parent()?;
    if macos.file_name()? != "MacOS"
        || contents.file_name()? != "Contents"
        || contents.parent()?.extension()? != "app"
    {
        return None;
    }
    let framework = contents.join("Frameworks/Sparkle.framework/Sparkle");
    if !framework.is_file() {
        return None;
    }

    let app = NSApplication::sharedApplication(main);
    // SAFETY: AppKit's menu selectors run on the main thread and return retained
    // references. winit creates the application menu before the first window.
    let app_menu: Retained<AnyObject> = unsafe {
        let main_menu: Option<Retained<AnyObject>> = msg_send![&app, mainMenu];
        let main_menu = main_menu?;
        let count: isize = msg_send![&main_menu, numberOfItems];
        if count == 0 {
            return None;
        }
        let app_item: Option<Retained<AnyObject>> = msg_send![&main_menu, itemAtIndex: 0isize];
        let app_item = app_item?;
        let submenu: Option<Retained<AnyObject>> = msg_send![&app_item, submenu];
        submenu?
    };

    // SAFETY: the library comes from the installed app bundle. Keep it loaded
    // for the process lifetime because it registers Objective-C classes.
    let library = match unsafe { libloading::Library::new(&framework) } {
        Ok(library) => library,
        Err(err) => {
            eprintln!("could not load Sparkle: {err}");
            return None;
        }
    };
    std::mem::forget(library);

    let controller_class = AnyClass::get(c"SPUStandardUpdaterController")?;
    let menu_item_class = AnyClass::get(c"NSMenuItem")?;
    // SAFETY: these are the public Sparkle and AppKit initializers and actions.
    // Their objects are used only on the main thread.
    unsafe {
        let controller: Allocated<AnyObject> = msg_send![controller_class, alloc];
        let controller: Option<Retained<AnyObject>> = msg_send![
            controller,
            initWithStartingUpdater: Bool::NO,
            updaterDelegate: ptr::null::<AnyObject>(),
            userDriverDelegate: ptr::null::<AnyObject>(),
        ];
        let controller = controller?;

        let title = NSString::from_str("Check for Updates…");
        let key = NSString::from_str("");
        let item: Allocated<AnyObject> = msg_send![menu_item_class, alloc];
        let item: Option<Retained<AnyObject>> = msg_send![
            item,
            initWithTitle: &*title,
            action: sel!(checkForUpdates:),
            keyEquivalent: &*key,
        ];
        let item = item?;
        let _: () = msg_send![&item, setTarget: &*controller];
        let count: isize = msg_send![&app_menu, numberOfItems];
        let _: () = msg_send![&app_menu, insertItem: &*item, atIndex: count.min(1)];
        let _: () = msg_send![&controller, startUpdater];
        Some(controller)
    }
}
