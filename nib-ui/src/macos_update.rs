//! Adds the native update command and connects it to Sparkle when available.

use std::cell::OnceCell;
use std::ptr;

use objc2::msg_send;
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject, Bool, Sel};
use objc2::sel;
use objc2_app_kit::{NSAlert, NSAlertFirstButtonReturn, NSApplication, NSWorkspace};
use objc2_foundation::{MainThreadMarker, NSString, NSURL};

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

    let controller = load_controller();
    let delegate = app.delegate()?;
    let (target, action) = match &controller {
        Some(controller) => (Retained::as_ptr(controller), sel!(checkForUpdates:)),
        None => (
            Retained::as_ptr(&delegate).cast::<AnyObject>(),
            sel!(nibShowUpdateOptions:),
        ),
    };
    let menu_item_class = AnyClass::get(c"NSMenuItem")?;
    // SAFETY: the menu and its target are main-thread AppKit objects. The
    // application delegate stays alive even when the updater is unavailable.
    unsafe {
        let insert_item =
            |title: &str, key: &str, action: Sel, target: *const AnyObject, index: isize| {
                let title = NSString::from_str(title);
                let key = NSString::from_str(key);
                let item: Allocated<AnyObject> = msg_send![menu_item_class, alloc];
                let item: Option<Retained<AnyObject>> = msg_send![
                    item,
                    initWithTitle: &*title,
                    action: action,
                    keyEquivalent: &*key,
                ];
                let item = item?;
                let _: () = msg_send![&item, setTarget: target];
                let _: () = msg_send![&app_menu, insertItem: &*item, atIndex: index];
                Some(())
            };
        let count: isize = msg_send![&app_menu, numberOfItems];
        // Match AppKit's Quit action so this also works with localized menu titles.
        let update_index = (0..count)
            .find(|&index| {
                let candidate: Option<Retained<AnyObject>> =
                    msg_send![&app_menu, itemAtIndex: index];
                candidate.is_some_and(|candidate| {
                    let action: Option<Sel> = msg_send![&candidate, action];
                    action == Some(sel!(terminate:))
                })
            })
            .unwrap_or(count);
        insert_item(
            "Settings…",
            ",",
            sel!(nibShowSettings:),
            Retained::as_ptr(&delegate).cast::<AnyObject>(),
            update_index,
        )?;
        insert_item("Check for Updates…", "", action, target, update_index + 1)?;
        if let Some(controller) = &controller {
            let _: () = msg_send![controller, startUpdater];
        }
    }
    controller
}

fn load_controller() -> Option<Retained<AnyObject>> {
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
    // SAFETY: this is the public Sparkle initializer, called on the main thread.
    unsafe {
        let controller: Allocated<AnyObject> = msg_send![controller_class, alloc];
        msg_send![
            controller,
            initWithStartingUpdater: Bool::NO,
            updaterDelegate: ptr::null::<AnyObject>(),
            userDriverDelegate: ptr::null::<AnyObject>(),
        ]
    }
}

/// AppKit action installed on the native application delegate.
pub(crate) extern "C" fn show_update_options(
    _this: *mut AnyObject,
    _selector: Sel,
    _sender: *mut AnyObject,
) {
    let Some(main) = MainThreadMarker::new() else {
        return;
    };
    let alert = NSAlert::new(main);
    alert.setMessageText(&NSString::from_str("Check for Updates"));
    alert.setInformativeText(&NSString::from_str(
        "This build uses manual updates. Open GitHub Releases to check for a newer version.",
    ));
    alert.addButtonWithTitle(&NSString::from_str("Open GitHub Releases"));
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    if alert.runModal() == NSAlertFirstButtonReturn {
        let url = NSString::from_str("https://github.com/dereknguyen269/nib-code/releases");
        if let Some(url) = NSURL::URLWithString(&url) {
            NSWorkspace::sharedWorkspace().openURL(&url);
        }
    }
}
