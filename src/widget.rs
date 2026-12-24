//! The focus timer outside the browser: a small pane of glass above all other
//! windows, on every desktop and beside full-screen apps.
//!
//! It is a process of its own (`andrei-os widget`) because AppKit wants the main
//! thread for itself, and so that a crash here cannot take the server along. It
//! knows nothing about sessions or tasks: the server writes what to show to its
//! stdin, one line of JSON each time something changes, and it prints what was
//! clicked. When the server ends, so does stdin, and with it this process.

use std::cell::{Cell, OnceCell, RefCell};
use std::io::{BufRead, Write};
use std::time::{SystemTime, UNIX_EPOCH};

use block2::RcBlock;
use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::NSObjectProtocol;
use objc2::{
    AnyThread, ClassType, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    sel,
};
use objc2_app_kit::{
    NSAnimatablePropertyContainer, NSAnimationContext, NSAppearance, NSAppearanceCustomization,
    NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSApplication, NSApplicationActivationPolicy,
    NSBackingStoreType, NSBezierPath, NSButton, NSColor, NSEvent, NSFloatingWindowLevel, NSFont,
    NSFontWeightMedium, NSFontWeightSemibold, NSGlassEffectView, NSGradient,
    NSGradientDrawingOptions, NSImage, NSImageSymbolConfiguration, NSLineBreakMode, NSPanel,
    NSScreen, NSTextAlignment, NSTextField, NSTrackingArea, NSTrackingAreaOptions, NSView,
    NSWindowAnimationBehavior, NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_foundation::{
    NSPoint, NSRect, NSRunLoop, NSRunLoopCommonModes, NSSize, NSString, NSTimer, ns_string,
};
use serde::{Deserialize, Serialize};

/// What the server says: this, or `null` for nothing at all.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Face {
    /// The task, or what is going on.
    pub title: String,
    pub rest: bool,
    /// When it is running: until when, in unix ms.
    pub ends: Option<i64>,
    /// When it stands still: the ms left.
    pub left: i64,
    pub length: i64,
    /// Sessions done before the long break, of how many.
    pub done: i64,
    pub every: i64,
    pub button: Button,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Button {
    Start,
    Pause,
    SkipBreak,
}

/// What the widget says.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Click {
    Button,
    Stop,
    Hide,
}

const SIZE: NSSize = NSSize::new(236.0, 178.0);
const RADIUS: f64 = 26.0;
const BUTTON: f64 = 36.0;
const DOTS_Y: f64 = 108.0;
const BUTTON_Y: f64 = SIZE.height - BUTTON - 16.0;

struct Parts {
    panel: Retained<NSPanel>,
    title: Retained<NSTextField>,
    time: Retained<NSTextField>,
    main: Retained<Press>,
    /// Only there while the pointer is.
    hide: Retained<Press>,
    stop: Retained<Press>,
}

#[derive(Default)]
struct State {
    face: RefCell<Option<Face>>,
    hover: Cell<bool>,
    tick: RefCell<Option<Retained<NSTimer>>>,
    parts: OnceCell<Parts>,
}

define_class!(
    /// A button that works although its window never has the keyboard.
    #[unsafe(super(NSButton))]
    #[thread_kind = MainThreadOnly]
    #[name = "AndreiOSPress"]
    struct Press;

    impl Press {
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _: Option<&NSEvent>) -> bool {
            true
        }
    }
);

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "AndreiOSTimer"]
    #[ivars = State]
    struct Timer;

    unsafe impl NSObjectProtocol for Timer {}

    impl Timer {
        /// From the top down, like the web.
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _: Option<&NSEvent>) -> bool {
            true
        }

        /// Everything that is not a button is a handle to drag it by.
        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, at: NSPoint) -> Option<Retained<NSView>> {
            let hit: Option<Retained<NSView>> = unsafe { msg_send![super(self), hitTest: at] };
            hit.map(|v| {
                if v.downcast_ref::<NSButton>().is_some() {
                    v
                } else {
                    Retained::into_super(self.retained())
                }
            })
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, e: &NSEvent) {
            self.parts().panel.performWindowDragWithEvent(e);
        }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, _: &NSEvent) {
            self.set_hover(true);
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _: &NSEvent) {
            self.set_hover(false);
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _: NSRect) {
            if let Some(face) = &*self.ivars().face.borrow() {
                self.draw(face);
            }
        }

        #[unsafe(method(pressed:))]
        fn pressed(&self, by: &NSButton) {
            let p = self.parts();
            let click = if by.isEqual(Some(&p.main)) {
                Click::Button
            } else if by.isEqual(Some(&p.stop)) {
                Click::Stop
            } else {
                Click::Hide
            };
            let mut out = std::io::stdout().lock();
            // the server is gone when this fails, and stdin says so too
            let _ = serde_json::to_writer(&mut out, &click);
            let _ = out.write_all(b"\n").and_then(|()| out.flush());
        }
    }
);

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// "24:59"; rounded up, as on the page, so both change at the same moment.
fn clock(ms: i64) -> String {
    let s = (ms + 999) / 1000;
    format!("{}:{:02}", s / 60, s % 60)
}

fn symbol(name: &str, size: f64) -> Option<Retained<NSImage>> {
    let image = NSImage::imageWithSystemSymbolName_accessibilityDescription(
        &NSString::from_str(name),
        None,
    )?;
    let look = NSImageSymbolConfiguration::configurationWithPointSize_weight(size, unsafe {
        NSFontWeightSemibold
    });
    image.imageWithSymbolConfiguration(&look)
}

fn rgb(hex: u32, alpha: f64) -> Retained<NSColor> {
    let part = |shift: u32| f64::from((hex >> shift) & 0xff) / 255.0;
    NSColor::colorWithSRGBRed_green_blue_alpha(part(16), part(8), part(0), alpha)
}

/// The app's own colours, `--accent` and the green of breaks.
fn accent(rest: bool, dark: bool, alpha: f64) -> Retained<NSColor> {
    let hex = match (rest, dark) {
        (false, false) => 0x3644c2,
        (false, true) => 0xa5b2ff,
        (true, false) => 0x0f8a5f,
        (true, true) => 0x6fd39c,
    };
    rgb(hex, alpha)
}

fn is_dark(a: &NSAppearance) -> bool {
    use objc2_foundation::NSArray;
    let names = unsafe { [NSAppearanceNameAqua, NSAppearanceNameDarkAqua] };
    a.bestMatchFromAppearancesWithNames(&NSArray::from_slice(&names))
        .is_some_and(|n| &*n == unsafe { NSAppearanceNameDarkAqua })
}

fn pill(x: f64, y: f64, width: f64, height: f64) -> Retained<NSBezierPath> {
    let r = height.min(width) / 2.0;
    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
        NSRect::new(NSPoint::new(x, y), NSSize::new(width, height)),
        r,
        r,
    )
}

impl Face {
    fn left(&self) -> i64 {
        self.ends.map_or(self.left, |e| (e - now()).max(0))
    }

    /// How far the phase has gone, 0 to 1.
    fn part(&self) -> f64 {
        1.0 - (self.left() as f64 / self.length.max(1) as f64).clamp(0.0, 1.0)
    }
}

impl Timer {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(State::default());
        let this: Retained<Self> =
            unsafe { msg_send![super(this), initWithFrame: NSRect::new(NSPoint::ZERO, SIZE)] };
        let _ = this.ivars().parts.set(this.build(mtm));
        this
    }

    fn retained(&self) -> Retained<Self> {
        objc2::Message::retain(self)
    }

    fn parts(&self) -> &Parts {
        self.ivars().parts.get().expect("built in `new`")
    }

    fn label(&self, y: f64, height: f64, inset: f64, font: &NSFont) -> Retained<NSTextField> {
        let l = NSTextField::labelWithString(ns_string!(""), self.mtm());
        l.setFrame(NSRect::new(
            NSPoint::new(inset, y),
            NSSize::new(SIZE.width - 2.0 * inset, height),
        ));
        l.setFont(Some(font));
        l.setAlignment(NSTextAlignment::Center);
        l.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        self.addSubview(&l);
        l
    }

    fn press(&self, x: f64, y: f64, size: f64, name: &str) -> Retained<Press> {
        let b: Retained<Press> = unsafe { msg_send![Press::class(), new] };
        b.setFrame(NSRect::new(NSPoint::new(x, y), NSSize::new(size, size)));
        b.setBordered(false);
        b.setTitle(ns_string!(""));
        b.setImage(symbol(name, 10.0).as_deref());
        unsafe {
            b.setTarget(Some(self));
            b.setAction(Some(sel!(pressed:)));
        }
        self.addSubview(&b);
        b
    }

    fn build(&self, mtm: MainThreadMarker) -> Parts {
        let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
            NSPanel::alloc(mtm),
            NSRect::new(NSPoint::ZERO, SIZE),
            // clicking it must not take the keyboard from what you are working in
            NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
            NSBackingStoreType::Buffered,
            false,
        );
        unsafe { panel.setReleasedWhenClosed(false) };
        panel.setLevel(NSFloatingWindowLevel);
        panel.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::Stationary
                | NSWindowCollectionBehavior::IgnoresCycle,
        );
        panel.setHidesOnDeactivate(false);
        panel.setOpaque(false);
        panel.setBackgroundColor(Some(&NSColor::clearColor()));
        panel.setHasShadow(true);
        panel.setIgnoresMouseEvents(false); // said outright, the clear parts of the glass count too
        panel.setAnimationBehavior(NSWindowAnimationBehavior::None); // it has its own
        panel.setTitle(ns_string!("Focus timer"));
        panel.setAlphaValue(0.0);

        let glass = NSGlassEffectView::new(mtm);
        glass.setFrame(NSRect::new(NSPoint::ZERO, SIZE));
        glass.setCornerRadius(RADIUS);
        glass.setContentView(Some(self));
        panel.setContentView(Some(&glass));

        let medium = unsafe { NSFontWeightMedium };
        let title = self.label(
            27.0,
            18.0,
            18.0,
            &NSFont::systemFontOfSize_weight(13.0, medium),
        );
        title.setTextColor(Some(&NSColor::labelColor().colorWithAlphaComponent(0.7)));
        // digits of one width: the time must not shift as it runs
        let time = self.label(
            41.0,
            62.0,
            4.0,
            &NSFont::monospacedDigitSystemFontOfSize_weight(54.0, medium),
        );

        let main = self.press((SIZE.width - BUTTON) / 2.0, BUTTON_Y, BUTTON, "pause.fill");
        let hide = self.press(9.0, 9.0, 22.0, "xmark");
        hide.setToolTip(Some(ns_string!(
            "Hide until you have been back in AndreiOS"
        )));
        let stop = self.press(SIZE.width - 31.0, 9.0, 22.0, "stop.fill");
        stop.setToolTip(Some(ns_string!("Stop the timer")));
        for b in [&hide, &stop] {
            b.setContentTintColor(Some(&NSColor::secondaryLabelColor()));
            b.setAlphaValue(0.0);
        }

        let area = unsafe {
            NSTrackingArea::initWithRect_options_owner_userInfo(
                NSTrackingArea::alloc(),
                NSRect::ZERO,
                NSTrackingAreaOptions::MouseEnteredAndExited
                    | NSTrackingAreaOptions::ActiveAlways
                    | NSTrackingAreaOptions::InVisibleRect,
                Some(self),
                None,
            )
        };
        self.addTrackingArea(&area);
        Parts {
            panel,
            title,
            time,
            main,
            hide,
            stop,
        }
    }

    fn set_hover(&self, on: bool) {
        self.ivars().hover.set(on);
        let p = self.parts();
        for b in [&p.hide, &p.stop] {
            b.animator().setAlphaValue(if on { 1.0 } else { 0.0 });
        }
        self.setNeedsDisplay(true);
    }

    fn draw(&self, face: &Face) {
        let dark = is_dark(&self.effectiveAppearance());
        let color = |alpha| accent(face.rest, dark, alpha);
        // a glow from below, in the colour of what is going on
        let glow = NSGradient::initWithStartingColor_endingColor(
            NSGradient::alloc(),
            &color(if dark { 0.26 } else { 0.2 }),
            &color(0.0),
        );
        if let Some(glow) = glow {
            let below = NSPoint::new(SIZE.width / 2.0, SIZE.height + 10.0);
            glow.drawFromCenter_radius_toCenter_radius_options(
                below,
                0.0,
                below,
                SIZE.width * 0.72,
                NSGradientDrawingOptions::empty(),
            );
        }
        // the circle behind the button
        color(if self.ivars().hover.get() { 0.24 } else { 0.15 }).setFill();
        pill((SIZE.width - BUTTON) / 2.0, BUTTON_Y, BUTTON, BUTTON).fill();

        // One dot per session. The current one is stretched and fills up; in a
        // break it is the last finished one, and it runs empty.
        const DOT: f64 = 7.0;
        const LONG: f64 = 26.0;
        const GAP: f64 = 6.0;
        let current = if face.rest { face.done - 1 } else { face.done };
        let part = if face.rest {
            1.0 - face.part()
        } else {
            face.part()
        };
        let width = (face.every - 1) as f64 * (DOT + GAP) + LONG;
        let mut x = (SIZE.width - width) / 2.0;
        for i in 0..face.every {
            let w = if i == current { LONG } else { DOT };
            color(if i < face.done && i != current {
                1.0
            } else {
                0.22
            })
            .setFill();
            pill(x, DOTS_Y, w, DOT).fill();
            if i == current && part > 0.0 {
                color(1.0).setFill();
                pill(x, DOTS_Y, (w * part).max(DOT), DOT).fill();
            }
            x += w + GAP;
        }
    }

    fn show(&self, face: Option<Face>) {
        let was = self.ivars().face.replace(face.clone());
        let p = self.parts();
        let Some(f) = face else {
            if was.is_some() {
                self.fade(0.0);
            }
            return;
        };
        p.title.setStringValue(&NSString::from_str(&f.title));
        p.title.setToolTip(Some(&NSString::from_str(&f.title)));
        let running = f.ends.is_some();
        let ink = if running {
            NSColor::labelColor()
        } else {
            NSColor::labelColor().colorWithAlphaComponent(0.55)
        };
        p.time.setTextColor(Some(&ink));
        let (name, tip) = match f.button {
            Button::Start => ("play.fill", ns_string!("Start")),
            Button::Pause => ("pause.fill", ns_string!("Pause")),
            Button::SkipBreak => ("forward.end.fill", ns_string!("Skip the break")),
        };
        p.main.setImage(symbol(name, 14.0).as_deref());
        p.main.setToolTip(Some(tip));
        let rest = f.rest;
        // asked again whenever the Mac turns light or dark
        let tint = RcBlock::new(move |a: std::ptr::NonNull<NSAppearance>| {
            let dark = is_dark(unsafe { a.as_ref() });
            std::ptr::NonNull::new(Retained::autorelease_ptr(accent(rest, dark, 1.0)))
                .expect("a colour")
        });
        let tint = unsafe { NSColor::colorWithName_dynamicProvider(None, &tint) };
        p.main.setContentTintColor(Some(&tint));
        self.tick();
        if was.is_none() {
            self.place();
            p.panel.orderFrontRegardless();
            self.fade(1.0);
        }
    }

    /// Show the time left, now and just after each second.
    fn tick(&self) {
        if let Some(t) = self.ivars().tick.take() {
            t.invalidate();
        }
        let (left, running) = match &*self.ivars().face.borrow() {
            Some(f) => (f.left(), f.ends.is_some()),
            None => return,
        };
        self.parts()
            .time
            .setStringValue(&NSString::from_str(&clock(left)));
        self.setNeedsDisplay(true);
        if !running || left == 0 {
            return; // the server says what comes next
        }
        let next = (left - 1) % 1000 + 1;
        let this = self.retained();
        let t = unsafe {
            NSTimer::timerWithTimeInterval_repeats_block(
                next as f64 / 1000.0 + 0.005,
                false,
                &RcBlock::new(move |_| this.tick()),
            )
        };
        // the usual mode stands still while the panel is dragged
        unsafe { NSRunLoop::mainRunLoop().addTimer_forMode(&t, NSRunLoopCommonModes) };
        self.ivars().tick.replace(Some(t));
    }

    /// Where it was left the last time, or at the top right.
    fn place(&self) {
        let panel = &self.parts().panel;
        let name = ns_string!("timer");
        let known = panel.setFrameUsingName(name);
        panel.setFrameAutosaveName(name);
        // that screen may be gone
        let at = panel.frame();
        let seen = NSScreen::screens(self.mtm()).iter().any(|s| {
            let v = s.visibleFrame();
            let (x, y) = (
                at.origin.x + SIZE.width / 2.0,
                at.origin.y + SIZE.height / 2.0,
            );
            (v.origin.x..v.origin.x + v.size.width).contains(&x)
                && (v.origin.y..v.origin.y + v.size.height).contains(&y)
        });
        if known && seen {
            return;
        }
        if let Some(s) = NSScreen::mainScreen(self.mtm()) {
            let v = s.visibleFrame();
            panel.setFrameOrigin(NSPoint::new(
                v.origin.x + v.size.width - SIZE.width - 20.0,
                v.origin.y + v.size.height - SIZE.height - 20.0,
            ));
        }
    }

    fn fade(&self, to: f64) {
        let panel = self.parts().panel.clone();
        let this = self.retained();
        NSAnimationContext::runAnimationGroup_completionHandler(
            &RcBlock::new(move |c: std::ptr::NonNull<NSAnimationContext>| {
                unsafe { c.as_ref() }.setDuration(0.18);
                panel.animator().setAlphaValue(to);
            }),
            Some(&RcBlock::new(move || {
                // it may be wanted again by now
                if this.ivars().face.borrow().is_none() {
                    this.parts().panel.orderOut(None);
                }
            })),
        );
    }
}

thread_local! {
    static TIMER: OnceCell<Retained<Timer>> = const { OnceCell::new() };
}

/// Run it: only from `main`, and only returns with the process.
pub fn run() -> anyhow::Result<()> {
    let mtm = MainThreadMarker::new()
        .ok_or_else(|| anyhow::anyhow!("the widget needs the main thread"))?;
    let app = NSApplication::sharedApplication(mtm);
    // Not an app that can come to the front: as `Accessory`, macOS gave it the
    // keyboard when it started. A panel shows and takes clicks without that.
    app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
    TIMER.with(|t| t.get_or_init(|| Timer::new(mtm)).setNeedsDisplay(true));
    std::thread::spawn(|| {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            match serde_json::from_str::<Option<Face>>(&line) {
                Ok(face) => DispatchQueue::main().exec_async(move || {
                    TIMER.with(|t| {
                        if let Some(t) = t.get() {
                            t.show(face);
                        }
                    });
                }),
                Err(e) => eprintln!("widget: {e}"),
            }
        }
        std::process::exit(0);
    });
    app.run();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_clock_rounds_up_like_the_page() {
        assert_eq!(clock(25 * 60_000), "25:00");
        assert_eq!(clock(24 * 60_000 + 59_001), "25:00");
        assert_eq!(clock(24 * 60_000 + 59_000), "24:59");
        assert_eq!(clock(1), "0:01");
        assert_eq!(clock(0), "0:00");
        assert_eq!(clock(90 * 60_000), "90:00");
    }
}
