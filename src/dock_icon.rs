//! The Dock icon of a program that runs outside an application bundle.
//!
//! macOS takes the icon of `Tabula.app` from its bundle. A bare executable, as started by
//! `cargo run`, has no bundle, so the Dock shows a generic icon until the program draws one.
//!
//! The icon is drawn through the Dock tile because `setApplicationIconImage` is an unsafe
//! function in `objc2-app-kit`, and this crate forbids unsafe code.
use objc2::{AnyThread, MainThreadMarker};
use objc2_app_kit::{NSApplication, NSImage, NSImageView};
use objc2_foundation::{NSBundle, NSData};
use tracing::warn;

const ICON: &[u8] = include_bytes!("../icons/tabula.png");

/// Draws the Dock icon, unless the program runs from a bundle, which has its own.
pub fn install() {
    if NSBundle::mainBundle().bundleIdentifier().is_some() {
        return;
    }
    let Some(main_thread) = MainThreadMarker::new() else {
        warn!("the Dock icon can only be set on the main thread");
        return;
    };
    let Some(image) = NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(ICON)) else {
        warn!("the Dock icon could not be decoded");
        return;
    };
    let view = NSImageView::imageViewWithImage(&image, main_thread);
    let tile = NSApplication::sharedApplication(main_thread).dockTile();
    tile.setContentView(Some(&view));
    tile.display();
}
