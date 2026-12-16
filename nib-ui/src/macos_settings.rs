//! Native editor preferences dialog used by Nib's application menu.

use objc2::MainThreadOnly;
use objc2_app_kit::{NSAlert, NSAlertFirstButtonReturn, NSPopUpButton, NSTextField, NSView};
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect, NSSize, NSString};

use crate::settings::{Settings, Theme, MAX_FONT_SIZE, MIN_FONT_SIZE};

pub(crate) fn edit(mut settings: Settings) -> Option<Settings> {
    let main = MainThreadMarker::new()?;
    let alert = NSAlert::new(main);
    alert.setMessageText(&NSString::from_str("Settings"));
    alert.addButtonWithTitle(&NSString::from_str("Save"));
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));

    let bounds = |x, y, w, h| NSRect::new(NSPoint::new(x, y), NSSize::new(w, h));
    let fields = NSView::initWithFrame(NSView::alloc(main), bounds(0.0, 0.0, 268.0, 58.0));
    for (label, y) in [("Color theme", 35.0), ("Editor text size (pt)", 6.0)] {
        let label = NSTextField::labelWithString(&NSString::from_str(label), main);
        label.setFrame(bounds(0.0, y, 160.0, 19.0));
        fields.addSubview(&label);
    }

    let theme = NSPopUpButton::initWithFrame_pullsDown(
        NSPopUpButton::alloc(main),
        bounds(164.0, 29.0, 104.0, 26.0),
        false,
    );
    theme.addItemWithTitle(&NSString::from_str("Light"));
    theme.addItemWithTitle(&NSString::from_str("Dark"));
    theme.selectItemAtIndex(isize::from(settings.theme == Theme::Dark));
    fields.addSubview(&theme);

    let size = NSTextField::textFieldWithString(
        &NSString::from_str(&settings.font_size.to_string()),
        main,
    );
    size.setFrame(bounds(164.0, 3.0, 104.0, 22.0));
    fields.addSubview(&size);
    alert.setAccessoryView(Some(&fields));

    while alert.runModal() == NSAlertFirstButtonReturn {
        if let Ok(value) = size.stringValue().to_string().trim().parse::<f32>() {
            if (MIN_FONT_SIZE..=MAX_FONT_SIZE).contains(&value) {
                settings.font_size = value;
                settings.theme = if theme.indexOfSelectedItem() == 0 {
                    Theme::Light
                } else {
                    Theme::Dark
                };
                return Some(settings);
            }
        }
        alert.setInformativeText(&NSString::from_str(&format!(
            "Enter a text size between {MIN_FONT_SIZE} and {MAX_FONT_SIZE} pt."
        )));
        alert.layout();
        alert.window().setInitialFirstResponder(Some(&size));
    }
    None
}
