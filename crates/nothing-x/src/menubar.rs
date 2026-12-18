//! Menu bar presence: a status item that opens a small designed panel (an `NSPopover`)
//! with the device, its batteries and quick controls, and a main window that hides to
//! the menu bar instead of quitting.
//!
//! * The red close button hides the window and removes the Dock icon; the app keeps
//!   running in the menu bar.
//! * "Open" brings the window and the Dock icon back.
//! * "Quit" (the panel, the app menu and ⌘Q) closes the window for real, so eframe saves
//!   the settings and returns from its run loop before the process ends.
//!
//! The panel is drawn by one custom view from a [`Model`] the app provides; it is
//! refreshed every second while it is open. All AppKit calls happen on the main thread.

use std::sync::atomic::{AtomicBool, Ordering};

/// Set when the user asked to quit: the next close request is let through.
static QUITTING: AtomicBool = AtomicBool::new(false);

pub fn quitting() -> bool {
    QUITTING.load(Ordering::SeqCst)
}

/// Connection state, shown as a coloured dot next to the status text.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Link {
    Connected,
    Connecting,
    Disconnected,
}

/// One battery ring.
#[derive(Clone, Debug)]
pub struct Gauge {
    pub label: String,
    pub percent: Option<u8>,
    pub charging: bool,
}

/// Pictogram of a choice tile (SF Symbols, with fallbacks).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Glyph {
    NoiseCancelling,
    Off,
    Transparency,
    Adaptive,
    Wind,
}

/// One tile of the choice row (e.g. a noise control mode).
#[derive(Clone, Debug)]
pub struct Choice {
    pub label: String,
    pub glyph: Glyph,
    pub selected: bool,
    pub enabled: bool,
    /// Handed back to the app when picked.
    pub action: u32,
}

/// An on/off row.
#[derive(Clone, Debug)]
pub struct Switch {
    pub label: String,
    pub on: bool,
    pub enabled: bool,
    /// Handed back to the app when flipped.
    pub action: u32,
}

/// What the panel shows; "Open" and "Quit" rows end it.
#[derive(Clone, Debug)]
pub struct Model {
    pub title: String,
    pub status: String,
    pub link: Link,
    pub gauges: Vec<Gauge>,
    pub choices_title: String,
    pub choices: Vec<Choice>,
    pub switches: Vec<Switch>,
    pub open: String,
    pub quit: String,
}

/// Brand colour of the selected tiles and switches (sRGB, 0–1).
#[derive(Clone, Copy, Debug)]
pub struct Accent(pub f64, pub f64, pub f64);

pub type Provider = Box<dyn Fn() -> Model>;
pub type Handler = Box<dyn Fn(u32)>;

/// Panel width in points.
const W: f64 = 304.0;
const PAD: f64 = 14.0;

/// Element rectangles, shared by drawing and hit testing. `(x, y, w, h)`, flipped.
#[derive(Default)]
struct Layout {
    height: f64,
    sep1: f64,
    gauges: Vec<(f64, f64, f64)>, // ring centre x, centre y, radius
    gauge_label_y: f64,
    choices_label_y: f64,
    choices: Vec<(f64, f64, f64, f64)>,
    switches: Vec<(f64, f64, f64, f64)>,
    sep2: f64,
    open: (f64, f64, f64, f64),
    quit: (f64, f64, f64, f64),
}

fn layout(m: &Model) -> Layout {
    let mut l = Layout::default();
    let mut y = 64.0;
    l.sep1 = y;
    if !m.gauges.is_empty() {
        let r = 23.0;
        let n = m.gauges.len() as f64;
        let col = (W - 2.0 * PAD) / n;
        for i in 0..m.gauges.len() {
            let cx = PAD + col * (i as f64 + 0.5);
            l.gauges.push((cx, y + 14.0 + r, r));
        }
        l.gauge_label_y = y + 14.0 + 2.0 * r + 6.0;
        y = l.gauge_label_y + 16.0 + 8.0;
    }
    if !m.choices.is_empty() {
        l.choices_label_y = y + 6.0;
        y += 26.0;
        let n = m.choices.len() as f64;
        let gap = 8.0;
        let tw = (W - 2.0 * PAD - gap * (n - 1.0)) / n;
        for i in 0..m.choices.len() {
            l.choices.push((PAD + (tw + gap) * i as f64, y, tw, 60.0));
        }
        y += 60.0 + 10.0;
    }
    for _ in &m.switches {
        l.switches.push((PAD, y, W - 2.0 * PAD, 28.0));
        y += 28.0;
    }
    if !m.switches.is_empty() {
        y += 4.0;
    }
    l.sep2 = y;
    y += 6.0;
    l.open = (6.0, y, W - 12.0, 26.0);
    y += 26.0;
    l.quit = (6.0, y, W - 12.0, 26.0);
    y += 26.0 + 6.0;
    l.height = y;
    l
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Hit {
    Choice(usize),
    Switch(usize),
    Open,
    Quit,
}

fn inside((x, y, w, h): (f64, f64, f64, f64), px: f64, py: f64) -> bool {
    px >= x && px < x + w && py >= y && py < y + h
}

fn hit(m: &Model, l: &Layout, px: f64, py: f64) -> Option<Hit> {
    if let Some(i) = l.choices.iter().position(|r| inside(*r, px, py)) {
        return m.choices[i].enabled.then_some(Hit::Choice(i));
    }
    if let Some(i) = l.switches.iter().position(|r| inside(*r, px, py)) {
        return m.switches[i].enabled.then_some(Hit::Switch(i));
    }
    if inside(l.open, px, py) {
        return Some(Hit::Open);
    }
    if inside(l.quit, px, py) {
        return Some(Hit::Quit);
    }
    None
}

#[cfg(target_os = "macos")]
mod imp {
    use std::cell::{Cell, RefCell};
    use std::ptr::NonNull;
    use std::sync::atomic::Ordering;
    use std::time::Instant;

    use block2::RcBlock;
    use objc2::rc::{Retained, Weak};
    use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject};
    use objc2::{
        AllocAnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
        sel,
    };
    use objc2_app_kit::{
        NSAffineTransformNSAppKitAdditions, NSAppearance, NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSApplication,
        NSApplicationActivationPolicy, NSBezierPath, NSBitmapImageFileType, NSColor,
        NSCompositingOperation, NSEvent, NSEventMask, NSFont, NSFontAttributeName,
        NSFontWeightMedium, NSFontWeightRegular, NSFontWeightSemibold,
        NSForegroundColorAttributeName, NSImage, NSLineCapStyle, NSPopover, NSPopoverBehavior,
        NSPopoverDelegate, NSRectFillUsingOperation, NSStatusBar, NSStatusItem,
        NSStringDrawing, NSTrackingArea, NSTrackingAreaOptions, NSVariableStatusItemLength,
        NSView, NSViewController,
    };
    use objc2_foundation::{
        NSData, NSDictionary, NSNotification, NSPoint, NSRect, NSRectEdge, NSSize, NSString,
        NSTimer,
    };

    use super::{
        Accent, Glyph, Handler, Hit, Layout, Link, Model, Provider, QUITTING, W, hit, layout,
    };

    // -----------------------------------------------------------------------------------
    // drawing helpers (flipped view coordinates)
    // -----------------------------------------------------------------------------------

    fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
        NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
    }

    fn font(size: f64, weight: f64) -> Retained<NSFont> {
        NSFont::systemFontOfSize_weight(size, weight)
    }

    fn attrs(font: &NSFont, color: &NSColor) -> Retained<NSDictionary<NSString, AnyObject>> {
        let keys: [&NSString; 2] = unsafe { [NSFontAttributeName, NSForegroundColorAttributeName] };
        let font: &AnyObject = font;
        let color: &AnyObject = color;
        NSDictionary::from_slices(&keys, &[font, color])
    }

    fn text_size(s: &str, a: &NSDictionary<NSString, AnyObject>) -> NSSize {
        unsafe { NSString::from_str(s).sizeWithAttributes(Some(a)) }
    }

    fn draw_text(s: &str, x: f64, y: f64, a: &NSDictionary<NSString, AnyObject>) {
        unsafe { NSString::from_str(s).drawAtPoint_withAttributes(NSPoint::new(x, y), Some(a)) };
    }

    /// Largest font size (down from `size`) at which `s` fits `max_w`.
    fn fitting_size(s: &str, size: f64, weight: f64, max_w: f64) -> f64 {
        let label = NSColor::labelColor();
        let mut size = size;
        while size > 8.5 && text_size(s, &attrs(&font(size, weight), &label)).width > max_w {
            size -= 0.5;
        }
        size
    }

    /// Draws `s` centred on `cx`.
    fn draw_centered(s: &str, cx: f64, y: f64, size: f64, weight: f64, color: &NSColor) {
        let a = attrs(&font(size, weight), color);
        let sz = text_size(s, &a);
        draw_text(s, cx - sz.width / 2.0, y + (12.0 - size) / 2.0, &a);
    }

    fn fill_rounded(r: NSRect, radius: f64, color: &NSColor) {
        color.setFill();
        NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(r, radius, radius).fill();
    }

    fn accent_color(a: Accent) -> Retained<NSColor> {
        NSColor::colorWithSRGBRed_green_blue_alpha(a.0, a.1, a.2, 1.0)
    }

    /// SF Symbol for a glyph (first name the system knows), tinted.
    fn symbol(g: Glyph, color: &NSColor) -> Option<Retained<NSImage>> {
        let names: &[&str] = match g {
            Glyph::NoiseCancelling => &["waveform.slash", "speaker.slash.fill"],
            Glyph::Off => &["ear", "circle"],
            Glyph::Transparency => &["ear.and.waveform", "ear", "waveform"],
            Glyph::Adaptive => &["sparkles", "wand.and.stars"],
            Glyph::Wind => &["wind"],
        };
        let image = names.iter().find_map(|n| {
            NSImage::imageWithSystemSymbolName_accessibilityDescription(&NSString::from_str(n), None)
        })?;
        let size = image.size();
        let tinted: Retained<NSImage> = unsafe { msg_send![&*image, copy] };
        #[allow(deprecated)]
        tinted.lockFocus();
        color.set();
        NSRectFillUsingOperation(rect(0.0, 0.0, size.width, size.height), NSCompositingOperation::SourceAtop);
        #[allow(deprecated)]
        tinted.unlockFocus();
        Some(tinted)
    }

    fn draw_bolt(x: f64, y: f64, color: &NSColor) {
        // A small lightning bolt, 7 × 11 pt, top-left at (x, y).
        let p = NSBezierPath::new();
        p.moveToPoint(NSPoint::new(x + 4.5, y));
        p.lineToPoint(NSPoint::new(x, y + 6.3));
        p.lineToPoint(NSPoint::new(x + 3.0, y + 6.3));
        p.lineToPoint(NSPoint::new(x + 2.2, y + 11.0));
        p.lineToPoint(NSPoint::new(x + 7.0, y + 4.4));
        p.lineToPoint(NSPoint::new(x + 4.0, y + 4.4));
        p.closePath();
        color.setFill();
        p.fill();
    }

    fn battery_color(percent: Option<u8>) -> Retained<NSColor> {
        match percent {
            Some(p) if p <= 10 => NSColor::systemRedColor(),
            Some(p) if p <= 20 => NSColor::systemOrangeColor(),
            Some(_) => NSColor::systemGreenColor(),
            None => NSColor::tertiaryLabelColor(),
        }
    }

    fn draw_panel(m: &Model, l: &Layout, hover: Option<Hit>, accent: Accent, backdrop: Option<bool>) {
        let label = NSColor::labelColor();
        let secondary = NSColor::secondaryLabelColor();
        if let Some(dark) = backdrop {
            // Stand-in for the popover material in offscreen renders.
            let bg = if dark {
                NSColor::colorWithSRGBRed_green_blue_alpha(0.17, 0.17, 0.18, 1.0)
            } else {
                NSColor::colorWithSRGBRed_green_blue_alpha(0.93, 0.93, 0.94, 1.0)
            };
            fill_rounded(rect(0.0, 0.0, W, l.height), 12.0, &bg);
        }

        // Header: app icon, device name, status dot and text.
        let mtm = MainThreadMarker::new().expect("main thread");
        if let Some(icon) = NSApplication::sharedApplication(mtm).applicationIconImage() {
            icon.drawInRect(rect(10.0, 10.0, 44.0, 44.0));
        }
        let title_a = attrs(&font(14.0, unsafe { NSFontWeightSemibold }), &label);
        let mut title = m.title.clone();
        let mut chars: Vec<char> = m.title.chars().collect();
        while text_size(&title, &title_a).width > W - 62.0 - 14.0 && chars.len() > 4 {
            chars.pop();
            title = format!("{}…", chars.iter().collect::<String>().trim_end());
        }
        draw_text(&title, 62.0, 13.0, &title_a);
        let dot = match m.link {
            Link::Connected => NSColor::systemGreenColor(),
            Link::Connecting => NSColor::systemOrangeColor(),
            Link::Disconnected => NSColor::tertiaryLabelColor(),
        };
        dot.setFill();
        NSBezierPath::bezierPathWithOvalInRect(rect(62.0, 39.0, 7.0, 7.0)).fill();
        let status_a = attrs(&font(11.5, unsafe { NSFontWeightRegular }), &secondary);
        draw_text(&m.status, 74.0, 35.0, &status_a);

        let sep = NSColor::separatorColor();
        sep.setFill();
        NSBezierPath::fillRect(rect(super::PAD, l.sep1, W - 2.0 * super::PAD, 1.0));

        // Batteries.
        for (g, &(cx, cy, r)) in m.gauges.iter().zip(&l.gauges) {
            let track = NSBezierPath::bezierPathWithOvalInRect(rect(cx - r, cy - r, 2.0 * r, 2.0 * r));
            track.setLineWidth(4.5);
            NSColor::quaternaryLabelColor().setStroke();
            track.stroke();
            if let Some(p) = g.percent {
                let arc = NSBezierPath::new();
                let end = -90.0 + 360.0 * (p.min(100) as f64) / 100.0;
                arc.appendBezierPathWithArcWithCenter_radius_startAngle_endAngle_clockwise(
                    NSPoint::new(cx, cy),
                    r,
                    -90.0,
                    end,
                    false,
                );
                arc.setLineWidth(4.5);
                arc.setLineCapStyle(NSLineCapStyle::Round);
                battery_color(g.percent).setStroke();
                arc.stroke();
            }
            let pct = g.percent.map(|p| format!("{p}%")).unwrap_or_else(|| "–".into());
            let a = attrs(
                &NSFont::monospacedDigitSystemFontOfSize_weight(12.5, unsafe { NSFontWeightSemibold }),
                &label,
            );
            let sz = text_size(&pct, &a);
            draw_text(&pct, cx - sz.width / 2.0, cy - sz.height / 2.0, &a);
            let la = attrs(&font(11.0, unsafe { NSFontWeightMedium }), &secondary);
            let lsz = text_size(&g.label, &la);
            let bolt = if g.charging { 10.0 } else { 0.0 };
            let x0 = cx - (lsz.width + bolt) / 2.0;
            if g.charging {
                draw_bolt(x0, l.gauge_label_y + 2.0, &NSColor::systemGreenColor());
            }
            draw_text(&g.label, x0 + bolt, l.gauge_label_y, &la);
        }

        // Choice tiles.
        if !m.choices.is_empty() {
            let a = attrs(&font(11.0, unsafe { NSFontWeightSemibold }), &secondary);
            draw_text(&m.choices_title, super::PAD + 2.0, l.choices_label_y, &a);
        }
        let accent_c = accent_color(accent);
        // One label size for the whole row, so the tiles read as a set.
        let tile_size = m
            .choices
            .iter()
            .zip(&l.choices)
            .map(|(c, r)| fitting_size(&c.label, 11.5, unsafe { NSFontWeightMedium }, r.2 - 10.0))
            .fold(11.5, f64::min);
        for (i, (c, &(x, y, w, h))) in m.choices.iter().zip(&l.choices).enumerate() {
            let hovered = hover == Some(Hit::Choice(i));
            let fill = if c.selected {
                accent_c.clone()
            } else if hovered {
                NSColor::tertiaryLabelColor().colorWithAlphaComponent(0.22)
            } else {
                NSColor::quaternaryLabelColor().colorWithAlphaComponent(0.16)
            };
            fill_rounded(rect(x, y, w, h), 11.0, &fill);
            let fg = if c.selected {
                NSColor::whiteColor()
            } else if c.enabled {
                label.clone()
            } else {
                NSColor::tertiaryLabelColor()
            };
            if let Some(img) = symbol(c.glyph, &fg) {
                let s = img.size();
                let gh = 19.0;
                let gw = s.width * gh / s.height.max(1.0);
                img.drawInRect(rect(x + w / 2.0 - gw / 2.0, y + 11.0, gw, gh));
            }
            draw_centered(&c.label, x + w / 2.0, y + 37.0, tile_size, unsafe { NSFontWeightMedium }, &fg);
        }

        // Switch rows.
        for (i, (s, &(x, y, w, h))) in m.switches.iter().zip(&l.switches).enumerate() {
            let fg = if s.enabled { label.clone() } else { NSColor::tertiaryLabelColor() };
            let a = attrs(&font(13.0, unsafe { NSFontWeightRegular }), &fg);
            let sz = text_size(&s.label, &a);
            draw_text(&s.label, x + 2.0, y + (h - sz.height) / 2.0, &a);
            let (sw, sh) = (34.0, 20.0);
            let sx = x + w - sw;
            let sy = y + (h - sh) / 2.0;
            let track = if s.on {
                accent_c.clone()
            } else {
                NSColor::tertiaryLabelColor().colorWithAlphaComponent(
                    if hover == Some(Hit::Switch(i)) { 0.45 } else { 0.32 },
                )
            };
            let track = if s.enabled { track } else { track.colorWithAlphaComponent(0.4) };
            fill_rounded(rect(sx, sy, sw, sh), sh / 2.0, &track);
            let kx = if s.on { sx + sw - sh + 2.0 } else { sx + 2.0 };
            NSColor::whiteColor().setFill();
            NSBezierPath::bezierPathWithOvalInRect(rect(kx, sy + 2.0, sh - 4.0, sh - 4.0)).fill();
        }

        sep.setFill();
        NSBezierPath::fillRect(rect(super::PAD, l.sep2, W - 2.0 * super::PAD, 1.0));

        // Menu-like rows.
        for (text, r, h) in [(&m.open, l.open, Hit::Open), (&m.quit, l.quit, Hit::Quit)] {
            let hovered = hover == Some(h);
            if hovered {
                fill_rounded(rect(r.0, r.1, r.2, r.3), 6.0, &NSColor::selectedContentBackgroundColor());
            }
            let fg = if hovered { NSColor::whiteColor() } else { label.clone() };
            let a = attrs(&font(13.0, unsafe { NSFontWeightRegular }), &fg);
            let sz = text_size(text, &a);
            draw_text(text, r.0 + 10.0, r.1 + (r.3 - sz.height) / 2.0, &a);
        }
    }

    // -----------------------------------------------------------------------------------
    // the panel view
    // -----------------------------------------------------------------------------------

    struct ViewIvars {
        model: RefCell<Model>,
        hover: Cell<Option<Hit>>,
        accent: Accent,
        /// Offscreen renders paint a stand-in backdrop (`Some(dark)`).
        backdrop: Option<bool>,
        target: Option<Weak<Target>>,
    }

    define_class!(
        #[unsafe(super(NSView))]
        #[thread_kind = MainThreadOnly]
        #[name = "NothingXAppPanelView"]
        #[ivars = ViewIvars]
        struct PanelView;

        impl PanelView {
            #[unsafe(method(isFlipped))]
            fn is_flipped(&self) -> bool {
                true
            }

            #[unsafe(method(acceptsFirstMouse:))]
            fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
                true
            }

            #[unsafe(method(drawRect:))]
            fn draw_rect(&self, _dirty: NSRect) {
                let m = self.ivars().model.borrow();
                let l = layout(&m);
                draw_panel(&m, &l, self.ivars().hover.get(), self.ivars().accent, self.ivars().backdrop);
            }

            #[unsafe(method(updateTrackingAreas))]
            fn update_tracking_areas(&self) {
                for a in self.trackingAreas().iter() {
                    self.removeTrackingArea(&a);
                }
                let options = NSTrackingAreaOptions::MouseMoved
                    | NSTrackingAreaOptions::MouseEnteredAndExited
                    | NSTrackingAreaOptions::ActiveAlways
                    | NSTrackingAreaOptions::InVisibleRect;
                let area = unsafe {
                    NSTrackingArea::initWithRect_options_owner_userInfo(
                        NSTrackingArea::alloc(),
                        self.bounds(),
                        options,
                        Some(self),
                        None,
                    )
                };
                self.addTrackingArea(&area);
                unsafe { msg_send![super(self), updateTrackingAreas] }
            }

            #[unsafe(method(mouseMoved:))]
            fn mouse_moved(&self, event: &NSEvent) {
                self.set_hover(self.hit_at(event));
            }

            #[unsafe(method(mouseExited:))]
            fn mouse_exited(&self, _event: &NSEvent) {
                self.set_hover(None);
            }

            #[unsafe(method(mouseDown:))]
            fn mouse_down(&self, event: &NSEvent) {
                let Some(h) = self.hit_at(event) else {
                    return;
                };
                if let Some(target) = self.ivars().target.as_ref().and_then(|t| t.load()) {
                    target.on_hit(h);
                }
            }
        }
    );

    impl PanelView {
        fn create(
            mtm: MainThreadMarker,
            model: Model,
            accent: Accent,
            backdrop: Option<bool>,
            target: Option<&Target>,
        ) -> Retained<Self> {
            let h = layout(&model).height;
            let this = Self::alloc(mtm).set_ivars(ViewIvars {
                model: RefCell::new(model),
                hover: Cell::new(None),
                accent,
                backdrop,
                target: target.map(Weak::new),
            });
            unsafe { msg_send![super(this), initWithFrame: rect(0.0, 0.0, W, h)] }
        }

        fn hit_at(&self, event: &NSEvent) -> Option<Hit> {
            let p = self.convertPoint_fromView(event.locationInWindow(), None);
            let m = self.ivars().model.borrow();
            hit(&m, &layout(&m), p.x, p.y)
        }

        fn set_hover(&self, h: Option<Hit>) {
            if self.ivars().hover.get() != h {
                self.ivars().hover.set(h);
                self.setNeedsDisplay(true);
            }
        }

        /// New content; returns the height it needs.
        fn set_model(&self, model: Model) -> f64 {
            let h = layout(&model).height;
            *self.ivars().model.borrow_mut() = model;
            self.setNeedsDisplay(true);
            h
        }
    }

    // -----------------------------------------------------------------------------------
    // status item target and popover delegate
    // -----------------------------------------------------------------------------------

    struct Ivars {
        provider: Provider,
        handler: Handler,
        ctx: egui::Context,
        accent: Accent,
        item: RefCell<Option<Retained<NSStatusItem>>>,
        popover: RefCell<Option<Retained<NSPopover>>>,
        view: RefCell<Option<Retained<PanelView>>>,
        timer: RefCell<Option<Retained<NSTimer>>>,
        monitor: RefCell<Option<Retained<AnyObject>>>,
        closed_at: Cell<Option<Instant>>,
    }

    define_class!(
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[name = "NothingXAppMenuBarTarget"]
        #[ivars = Ivars]
        struct Target;

        impl Target {
            #[unsafe(method(toggle:))]
            fn toggle(&self, _sender: Option<&AnyObject>) {
                self.toggle_panel();
            }

            #[unsafe(method(tick:))]
            fn tick(&self, _timer: Option<&AnyObject>) {
                self.refresh();
            }

            #[unsafe(method(quitApp:))]
            fn quit_app(&self, _sender: Option<&AnyObject>) {
                self.quit();
            }

            /// Automated check: presses the first tile (or switch) of the open panel.
            #[unsafe(method(testHit:))]
            fn test_hit(&self, _sender: Option<&AnyObject>) {
                let counts = self.ivars().view.borrow().as_ref().map(|v| {
                    let m = v.ivars().model.borrow();
                    (m.choices.len(), m.switches.len())
                });
                match counts {
                    Some((c, _)) if c > 0 => self.on_hit(Hit::Choice(c - 1)),
                    Some((_, s)) if s > 0 => self.on_hit(Hit::Switch(0)),
                    _ => {}
                }
            }
        }

        unsafe impl NSObjectProtocol for Target {}

        unsafe impl NSPopoverDelegate for Target {
            #[unsafe(method(popoverDidClose:))]
            fn popover_did_close(&self, _n: &NSNotification) {
                self.ivars().closed_at.set(Some(Instant::now()));
                self.stop_watching();
            }
        }
    );

    impl Target {
        fn create(mtm: MainThreadMarker, ivars: Ivars) -> Retained<Self> {
            let this = Self::alloc(mtm).set_ivars(ivars);
            unsafe { msg_send![super(this), init] }
        }

        fn as_any(&self) -> &AnyObject {
            let obj: &NSObject = self;
            obj
        }

        fn toggle_panel(&self) {
            let Some(mtm) = MainThreadMarker::new() else {
                return;
            };
            let shown = self.ivars().popover.borrow().as_ref().is_some_and(|p| p.isShown());
            if shown {
                self.close_panel();
                return;
            }
            // A click on the status item first closes the transient popover; don't
            // reopen it on the same click.
            if self
                .ivars()
                .closed_at
                .get()
                .is_some_and(|t| t.elapsed().as_millis() < 250)
            {
                return;
            }
            let model = (self.ivars().provider)();
            let height = layout(&model).height;
            let view = PanelView::create(mtm, model, self.ivars().accent, None, Some(self));
            let controller = NSViewController::new(mtm);
            controller.setView(&view);
            let popover = NSPopover::new(mtm);
            popover.setBehavior(NSPopoverBehavior::Transient);
            popover.setAnimates(true);
            popover.setContentSize(NSSize::new(W, height));
            popover.setContentViewController(Some(&controller));
            popover.setDelegate(Some(ProtocolObject::from_ref(self)));
            let item = self.ivars().item.borrow().clone();
            let Some(button) = item.as_ref().and_then(|i| i.button(mtm)) else {
                return;
            };
            popover.showRelativeToRect_ofView_preferredEdge(button.bounds(), &button, NSRectEdge::MinY);
            *self.ivars().view.borrow_mut() = Some(view);
            *self.ivars().popover.borrow_mut() = Some(popover.clone());

            // Live values while open.
            let timer = unsafe {
                NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                    1.0,
                    self.as_any(),
                    sel!(tick:),
                    None,
                    true,
                )
            };
            *self.ivars().timer.borrow_mut() = Some(timer);
            // Clicks in other apps close it even when this app is not active.
            let p = popover.clone();
            let block = RcBlock::new(move |_e: NonNull<NSEvent>| unsafe { p.performClose(None) });
            let monitor = NSEvent::addGlobalMonitorForEventsMatchingMask_handler(
                NSEventMask::LeftMouseDown | NSEventMask::RightMouseDown,
                &block,
            );
            *self.ivars().monitor.borrow_mut() = monitor;
        }

        fn close_panel(&self) {
            let popover = self.ivars().popover.borrow().clone();
            if let Some(p) = popover
                && p.isShown()
            {
                unsafe { p.performClose(None) };
            }
            self.stop_watching();
        }

        fn stop_watching(&self) {
            if let Some(t) = self.ivars().timer.borrow_mut().take() {
                t.invalidate();
            }
            if let Some(m) = self.ivars().monitor.borrow_mut().take() {
                unsafe { NSEvent::removeMonitor(&m) };
            }
        }

        fn refresh(&self) {
            let view = self.ivars().view.borrow().clone();
            let popover = self.ivars().popover.borrow().clone();
            let (Some(view), Some(popover)) = (view, popover) else {
                return;
            };
            if !popover.isShown() {
                return;
            }
            let h = view.set_model((self.ivars().provider)());
            if (popover.contentSize().height - h).abs() > 0.5 {
                popover.setContentSize(NSSize::new(W, h));
            }
        }

        fn on_hit(&self, h: Hit) {
            let model = self.ivars().view.borrow().as_ref().map(|v| v.ivars().model.borrow().clone());
            let Some(model) = model else {
                return;
            };
            match h {
                Hit::Choice(i) => (self.ivars().handler)(model.choices[i].action),
                Hit::Switch(i) => (self.ivars().handler)(model.switches[i].action),
                Hit::Open => {
                    self.close_panel();
                    show_window();
                }
                Hit::Quit => {
                    self.quit();
                    return;
                }
            }
            self.ivars().ctx.request_repaint();
            self.refresh();
            // The session applies the change on its own thread: show it as soon as it has.
            unsafe {
                NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                    0.3,
                    self.as_any(),
                    sel!(tick:),
                    None,
                    false,
                );
            }
        }

        fn quit(&self) {
            QUITTING.store(true, Ordering::SeqCst);
            self.close_panel();
            // The window must be on screen for eframe to process the close.
            show_window();
            self.ivars().ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            self.ivars().ctx.request_repaint();
        }

        /// Sends the app menu's Quit item (⌘Q) through [`Target::quit`] instead of
        /// `terminate:`, which would end the process before eframe has saved.
        fn take_over_quit_item(&self, mtm: MainThreadMarker) {
            let Some(menu) = NSApplication::sharedApplication(mtm).mainMenu() else {
                return;
            };
            for top in menu.itemArray().iter() {
                let Some(sub) = top.submenu() else { continue };
                for item in sub.itemArray().iter() {
                    if item.action() == Some(sel!(terminate:)) {
                        unsafe {
                            item.setTarget(Some(self.as_any()));
                            item.setAction(Some(sel!(quitApp:)));
                        }
                    }
                }
            }
        }
    }

    thread_local! {
        static INSTALLED: RefCell<Option<Retained<Target>>> = const { RefCell::new(None) };
    }

    /// Adds the status item. `icon_png` is a black-on-transparent glyph (template image).
    pub fn install(
        ctx: &egui::Context,
        icon_png: &[u8],
        accent: Accent,
        provider: Provider,
        handler: Handler,
    ) -> bool {
        let Some(mtm) = MainThreadMarker::new() else {
            return false;
        };
        let target = Target::create(
            mtm,
            Ivars {
                provider,
                handler,
                ctx: ctx.clone(),
                accent,
                item: RefCell::new(None),
                popover: RefCell::new(None),
                view: RefCell::new(None),
                timer: RefCell::new(None),
                monitor: RefCell::new(None),
                closed_at: Cell::new(None),
            },
        );
        let item = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
        if let Some(button) = item.button(mtm) {
            let data = NSData::with_bytes(icon_png);
            if let Some(image) = NSImage::initWithData(NSImage::alloc(), &data) {
                image.setSize(NSSize::new(18.0, 18.0));
                image.setTemplate(true);
                button.setImage(Some(&image));
            }
            unsafe {
                button.setTarget(Some(target.as_any()));
                button.setAction(Some(sel!(toggle:)));
            }
        }
        *target.ivars().item.borrow_mut() = Some(item);
        target.take_over_quit_item(mtm);
        // Automated check: `MENUBAR_TEST_SCRIPT=1` opens the panel, presses a tile, closes
        // and reopens it, then quits from it.
        if std::env::var_os("MENUBAR_TEST_SCRIPT").is_some() {
            for (at, action) in [
                (2.0, sel!(toggle:)),
                (3.5, sel!(testHit:)),
                (5.5, sel!(toggle:)),
                (6.5, sel!(toggle:)),
                (8.0, sel!(quitApp:)),
            ] {
                unsafe {
                    NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                        at,
                        target.as_any(),
                        action,
                        None,
                        false,
                    );
                }
            }
        }
        // Automated check: `MENUBAR_TEST_QUIT_AFTER=<s>` presses the panel's Quit row.
        if let Some(secs) = std::env::var("MENUBAR_TEST_QUIT_AFTER")
            .ok()
            .and_then(|v| v.parse::<f64>().ok())
        {
            unsafe {
                NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                    secs,
                    target.as_any(),
                    sel!(quitApp:),
                    None,
                    false,
                );
            }
        }
        INSTALLED.with(|s| *s.borrow_mut() = Some(target));
        true
    }

    /// Removes the status item and drops every AppKit object this module holds. Call it
    /// on the main thread before the process ends.
    pub fn uninstall() {
        let Some(target) = INSTALLED.try_with(|s| s.borrow_mut().take()).ok().flatten() else {
            return;
        };
        target.close_panel();
        target.ivars().view.borrow_mut().take();
        target.ivars().popover.borrow_mut().take();
        if let Some(item) = target.ivars().item.borrow_mut().take() {
            NSStatusBar::systemStatusBar().removeStatusItem(&item);
        }
    }

    /// Quits the way the panel's Quit row and ⌘Q do (also used by automated checks).
    pub fn request_quit(ctx: &egui::Context) {
        QUITTING.store(true, Ordering::SeqCst);
        if let Some(target) = INSTALLED.try_with(|s| s.borrow().clone()).ok().flatten() {
            target.close_panel();
        }
        show_window();
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        ctx.request_repaint();
    }

    /// Ends the app the way the Dock's Quit and logging out do (`terminate:`), from the
    /// run loop rather than from inside the frame being drawn.
    pub fn terminate() {
        if let Some(mtm) = MainThreadMarker::new() {
            let app = NSApplication::sharedApplication(mtm);
            let obj: &NSObject = &app;
            unsafe {
                objc2_foundation::NSObjectNSDelayedPerforming::performSelector_withObject_afterDelay(
                    obj,
                    sel!(terminate:),
                    None,
                    0.0,
                )
            };
        }
    }

    /// Hides every window and the Dock icon; the status item stays.
    pub fn hide_window() {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let app = NSApplication::sharedApplication(mtm);
        for w in app.windows().iter() {
            w.orderOut(None);
        }
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    }

    /// Brings the window and the Dock icon back, in front.
    pub fn show_window() {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
        for w in app.windows().iter() {
            if w.contentView().is_some() && !w.isKindOfClass(objc2::class!(NSPanel)) {
                w.makeKeyAndOrderFront(None);
            }
        }
        #[allow(deprecated)]
        app.activateIgnoringOtherApps(true);
    }

    /// Sets the image AppKit uses as the app icon (bare binaries have none).
    pub fn set_app_icon(png: &[u8]) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let data = NSData::with_bytes(png);
        if let Some(image) = NSImage::initWithData(NSImage::alloc(), &data) {
            unsafe { NSApplication::sharedApplication(mtm).setApplicationIconImage(Some(&image)) };
        }
    }

    /// Offscreen render of the panel (visual checks): PNG bytes at 2×.
    pub fn render_png(model: Model, accent: Accent, dark: bool) -> Option<Vec<u8>> {
        let mtm = MainThreadMarker::new()?;
        let view = PanelView::create(mtm, model, accent, Some(dark), None);
        let name = unsafe { if dark { NSAppearanceNameDarkAqua } else { NSAppearanceNameAqua } };
        let appearance = NSAppearance::appearanceNamed(name)?;
        let bounds = view.bounds();
        let scale = 2.0;
        let image = NSImage::initWithSize(
            NSImage::alloc(),
            NSSize::new(bounds.size.width * scale, bounds.size.height * scale),
        );
        #[allow(deprecated)]
        image.lockFocusFlipped(true);
        let t = objc2_foundation::NSAffineTransform::new();
        t.scaleBy(scale);
        t.concat();
        let v = view.clone();
        let block = RcBlock::new(move || v.drawRect(bounds));
        appearance.performAsCurrentDrawingAppearance(&block);
        #[allow(deprecated)]
        image.unlockFocus();
        let tiff = image.TIFFRepresentation()?;
        let rep = objc2_app_kit::NSBitmapImageRep::imageRepWithData(&tiff)?;
        let png = unsafe {
            rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new())
        }?;
        Some(png.to_vec())
    }
}

#[cfg(target_os = "macos")]
pub use imp::{
    hide_window, install, render_png, request_quit, set_app_icon, show_window, terminate, uninstall,
};

#[cfg(not(target_os = "macos"))]
pub fn install(_: &egui::Context, _: &[u8], _: Accent, _: Provider, _: Handler) -> bool {
    false
}
#[cfg(not(target_os = "macos"))]
pub fn uninstall() {}
#[cfg(not(target_os = "macos"))]
pub fn hide_window() {}
#[cfg(not(target_os = "macos"))]
pub fn request_quit(_: &egui::Context) {}
#[cfg(not(target_os = "macos"))]
pub fn terminate() {}
#[cfg(not(target_os = "macos"))]
pub fn show_window() {}
#[cfg(not(target_os = "macos"))]
pub fn set_app_icon(_: &[u8]) {}
#[cfg(not(target_os = "macos"))]
pub fn render_png(_: Model, _: Accent, _: bool) -> Option<Vec<u8>> {
    None
}
