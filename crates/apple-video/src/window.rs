use std::cell::Cell;
use std::sync::Once;

use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSEventMask, NSView,
    NSWindow, NSWindowDelegate, NSWindowStyleMask,
};
use objc2_core_graphics::{CGColorSpace, kCGColorSpaceSRGB};
use objc2_foundation::{
    NSDate, NSDefaultRunLoopMode, NSNotification, NSPoint, NSRect, NSSize, NSString,
};
use objc2_metal::{MTLDevice, MTLPixelFormat};
use objc2_quartz_core::CAMetalLayer;
use playback_core::{Error, Result};

define_class!(
    // SAFETY: NSObject permits subclassing and the main-thread-only delegate owns plain Rust data.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[ivars = Cell<bool>]
    struct PlaybackMetalWindowDelegate;

    // SAFETY: NSObjectProtocol has no additional requirements.
    unsafe impl NSObjectProtocol for PlaybackMetalWindowDelegate {}

    // SAFETY: AppKit calls this main-thread delegate with the declared notification signature.
    unsafe impl NSWindowDelegate for PlaybackMetalWindowDelegate {
        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, _notification: &NSNotification) {
            self.ivars().set(true);
        }
    }
);

impl PlaybackMetalWindowDelegate {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let delegate = mtm.alloc::<Self>().set_ivars(Cell::new(false));
        // SAFETY: The object was allocated on the main thread with its ivars initialized.
        unsafe { msg_send![super(delegate), init] }
    }
}

pub(super) struct Window {
    app: Retained<NSApplication>,
    window: Retained<NSWindow>,
    view: Retained<NSView>,
    delegate: Retained<PlaybackMetalWindowDelegate>,
    pub(super) layer: Retained<CAMetalLayer>,
}

impl Window {
    pub(super) fn new(
        mtm: MainThreadMarker,
        width: u32,
        height: u32,
        title: &str,
        device: &ProtocolObject<dyn MTLDevice>,
    ) -> Result<Self> {
        let app = NSApplication::sharedApplication(mtm);
        if !app.isRunning() {
            if !app.setActivationPolicy(NSApplicationActivationPolicy::Regular) {
                return Err(Error::Backend("activate the AppKit application".into()));
            }
            static LAUNCH: Once = Once::new();
            LAUNCH.call_once(|| app.finishLaunching());
        }

        let rect = NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(f64::from(width), f64::from(height)),
        );
        let style = NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::Miniaturizable
            | NSWindowStyleMask::Resizable;
        // SAFETY: AppKit initialization is on the main thread with a valid content
        // rectangle and a standard buffered window style.
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                mtm.alloc(),
                rect,
                style,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        // SAFETY: Rust's Retained owner releases the allocation. Closing must not give
        // up that same ownership from inside AppKit.
        unsafe { window.setReleasedWhenClosed(false) };
        let view = window
            .contentView()
            .ok_or_else(|| Error::Backend("AppKit window has no content view".into()))?;
        let layer = CAMetalLayer::new();
        // SAFETY: Apple's CoreGraphics exports the immutable sRGB name for the
        // lifetime of the process.
        let color_space = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }))
            .ok_or_else(|| Error::Backend("create the sRGB output color space".into()))?;
        layer.setColorspace(Some(&color_space));
        layer.setDevice(Some(device));
        layer.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
        layer.setFramebufferOnly(true);
        layer.setOpaque(true);
        layer.setAllowsNextDrawableTimeout(true);
        // Installing the custom backing layer before enabling it selects layer hosting.
        view.setLayer(Some(&layer));
        view.setWantsLayer(true);

        let delegate = PlaybackMetalWindowDelegate::new(mtm);
        window.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        window.setTitle(&NSString::from_str(title));
        // Establish the target screen before converting the requested backing pixels to points.
        window.center();
        let surface = Self {
            app,
            window,
            view,
            delegate,
            layer,
        };
        surface.resize(width, height);
        surface.window.center();
        surface.window.makeKeyAndOrderFront(None);
        #[allow(
            deprecated,
            reason = "This activation API supports pre-macOS 14 versions"
        )]
        surface.app.activateIgnoringOtherApps(true);
        Ok(surface)
    }

    pub(super) fn resize(&self, width: u32, height: u32) {
        let scale = self.window.backingScaleFactor();
        self.window.setContentSize(NSSize::new(
            f64::from(width) / scale,
            f64::from(height) / scale,
        ));
    }

    pub(super) fn update_drawable_size(&self) -> bool {
        let scale = self.window.backingScaleFactor();
        let bounds = self.view.bounds();
        let backing = self.view.convertRectToBacking(bounds);
        let size = NSSize::new(
            backing.size.width.round().max(1.0),
            backing.size.height.round().max(1.0),
        );
        self.layer.setFrame(bounds);
        self.layer.setContentsScale(scale);
        if size == self.layer.drawableSize() {
            return false;
        }
        self.layer.setDrawableSize(size);
        true
    }

    pub(super) fn is_visible(&self) -> bool {
        self.window.isVisible() && !self.window.isMiniaturized()
    }

    pub(super) fn pump(&self) -> Result<()> {
        // Applications that already run AppKit can let their own event loop dispatch.
        if !self.app.isRunning() {
            // SAFETY: Foundation exports a process-lifetime constant naming the standard run loop mode.
            let mode = unsafe { NSDefaultRunLoopMode };
            let now = NSDate::distantPast();
            for _ in 0..64 {
                let Some(event) = self.app.nextEventMatchingMask_untilDate_inMode_dequeue(
                    NSEventMask::Any,
                    Some(&now),
                    mode,
                    true,
                ) else {
                    break;
                };
                self.app.sendEvent(&event);
            }
            self.app.updateWindows();
        }
        if self.delegate.ivars().get() {
            return Err(Error::Backend(
                "the Metal playback window was closed".into(),
            ));
        }
        Ok(())
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        autoreleasepool(|_| {
            self.window.setDelegate(None);
            if !self.delegate.ivars().get() {
                self.window.close();
            }
        });
    }
}
