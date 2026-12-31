//! Status icon. Linux uses a StatusNotifier item. macOS uses a menu bar extra.

use std::sync::{Mutex, OnceLock};

use iced::futures::{SinkExt, StreamExt};
use iced::Subscription;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Idle,
    Sync,
    Error,
    Offline,
}

#[derive(Debug, Clone)]
pub enum Command {
    Open,
    Pair,
    Pause,
    Stop,
    Quit,
}

pub struct Handle {
    #[cfg(target_os = "linux")]
    inner: ksni::Handle<Icon>,
    #[cfg(target_os = "macos")]
    inner: Mutex<MacTray>,
}

impl Handle {
    pub fn set(&self, mode: Mode, paused: bool) {
        #[cfg(target_os = "linux")]
        self.inner.update(|icon| {
            icon.mode = mode;
            icon.paused = paused;
        });
        #[cfg(target_os = "macos")]
        if let Ok(mut tray) = self.inner.lock() {
            tray.set(mode, paused);
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = (self, mode, paused);
        }
    }
}

static INCOMING: OnceLock<Mutex<Option<futures_channel::mpsc::UnboundedReceiver<Command>>>> =
    OnceLock::new();

pub fn install() -> Option<Handle> {
    let (tx, rx) = futures_channel::mpsc::unbounded();
    let _ = INCOMING.set(Mutex::new(Some(rx)));
    #[cfg(target_os = "linux")]
    {
        start(tx).ok()
    }
    #[cfg(target_os = "macos")]
    {
        install_reopen(tx.clone());
        MacTray::new(tx).ok().map(|tray| Handle {
            inner: Mutex::new(tray),
        })
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        drop(tx);
        None
    }
}

pub fn listen() -> Subscription<Command> {
    Subscription::run(incoming)
}

fn incoming() -> impl iced::futures::Stream<Item = Command> {
    iced::stream::channel(4, async |mut sender| {
        let incoming = INCOMING
            .get()
            .and_then(|slot| slot.lock().ok().and_then(|mut guard| guard.take()));
        let Some(mut incoming) = incoming else {
            std::future::pending::<()>().await;
            return;
        };
        while let Some(command) = incoming.next().await {
            if sender.send(command).await.is_err() {
                break;
            }
        }
    })
}

#[cfg(target_os = "linux")]
struct Icon {
    tx: futures_channel::mpsc::UnboundedSender<Command>,
    mode: Mode,
    paused: bool,
}

#[cfg(target_os = "linux")]
fn start(tx: futures_channel::mpsc::UnboundedSender<Command>) -> Result<Handle, String> {
    let service = ksni::TrayService::new(Icon {
        tx,
        mode: Mode::Offline,
        paused: false,
    });
    let inner = service.handle();
    service.spawn();
    Ok(Handle { inner })
}

#[cfg(target_os = "linux")]
impl ksni::Tray for Icon {
    fn id(&self) -> String {
        "sinkd".into()
    }

    fn title(&self) -> String {
        "sinkd".into()
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        let _ = self.tx.unbounded_send(Command::Open);
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        [
            include_bytes!("../assets/brand/22.png").as_slice(),
            include_bytes!("../assets/brand/32.png"),
            include_bytes!("../assets/brand/48.png"),
            include_bytes!("../assets/brand/64.png"),
        ]
        .into_iter()
        .filter_map(|png| pixmap(self.mode, png))
        .collect()
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::StandardItem;
        let pause = if self.paused { "Resume" } else { "Pause" };
        vec![
            item("Open", Command::Open),
            item("Pair with hub...", Command::Pair),
            item(pause, Command::Pause),
            item("Stop sync", Command::Stop),
            StandardItem {
                label: "Quit".into(),
                activate: Box::new(|icon: &mut Self| {
                    let _ = icon.tx.unbounded_send(Command::Quit);
                }),
                ..Default::default()
            }
            .into(),
        ]
    }
}

#[cfg(target_os = "linux")]
fn item(label: &str, command: Command) -> ksni::MenuItem<Icon> {
    use ksni::menu::StandardItem;
    StandardItem {
        label: label.into(),
        activate: Box::new(move |icon: &mut Icon| {
            let _ = icon.tx.unbounded_send(command.clone());
        }),
        ..Default::default()
    }
    .into()
}

#[cfg(target_os = "linux")]
fn pixmap(mode: Mode, png: &[u8]) -> Option<ksni::Icon> {
    let image = image::load_from_memory(png).ok()?.to_rgba8();
    let (width, height) = image.dimensions();
    let mut pixels = image.into_raw();
    if let Some((red, green, blue)) = badge(mode) {
        stamp(&mut pixels, width, height, red, green, blue);
    }
    let mut data = Vec::with_capacity(pixels.len());
    for chunk in pixels.as_chunks::<4>().0 {
        // ksni wants ARGB in network order. PNG pixels are RGBA.
        data.extend_from_slice(&[chunk[3], chunk[0], chunk[1], chunk[2]]);
    }
    Some(ksni::Icon {
        width: i32::try_from(width).unwrap_or(0),
        height: i32::try_from(height).unwrap_or(0),
        data,
    })
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn badge(mode: Mode) -> Option<(u8, u8, u8)> {
    match mode {
        Mode::Idle => None,
        Mode::Sync => Some((0x7a, 0xb8, 0xe0)),
        Mode::Error => Some((0xe0, 0x7a, 0x6a)),
        Mode::Offline => Some((0x6a, 0x70, 0x6a)),
    }
}

/// A small status dot in the corner, with a dark ring so it reads on the mark.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn stamp(pixels: &mut [u8], width: u32, height: u32, red: u8, green: u8, blue: u8) {
    let radius = (width.min(height) / 5).max(3);
    let cx = width.saturating_sub(radius + 1);
    let cy = height.saturating_sub(radius + 1);
    let outer = radius * radius;
    let inner = radius.saturating_sub(2);
    let hole = inner * inner;
    let y0 = cy.saturating_sub(radius);
    let x0 = cx.saturating_sub(radius);
    for y in y0..(cy + radius).min(height) {
        for x in x0..(cx + radius).min(width) {
            let dx = i64::from(x) - i64::from(cx);
            let dy = i64::from(y) - i64::from(cy);
            let distance = u32::try_from(dx * dx + dy * dy).unwrap_or(u32::MAX);
            if distance > outer {
                continue;
            }
            let index = ((y * width + x) * 4) as usize;
            let (r, g, b) = if distance > hole {
                (0x14, 0x16, 0x14)
            } else {
                (red, green, blue)
            };
            pixels[index] = r;
            pixels[index + 1] = g;
            pixels[index + 2] = b;
            pixels[index + 3] = 0xff;
        }
    }
}

/// Dock click after the window is closed. winit does not deliver AppKit reopen,
/// and it panics if `NSApplication`'s delegate is replaced.
#[cfg(target_os = "macos")]
fn install_reopen(tx: futures_channel::mpsc::UnboundedSender<Command>) {
    use std::sync::OnceLock;

    use objc2::ffi;
    use objc2::runtime::{AnyClass, AnyObject, Bool, MethodImplementation, Sel};
    use objc2::sel;

    static REOPEN: OnceLock<futures_channel::mpsc::UnboundedSender<Command>> = OnceLock::new();
    let _ = REOPEN.set(tx);

    unsafe extern "C-unwind" fn reopen(
        _this: &AnyObject,
        _sel: Sel,
        _app: &AnyObject,
        _visible: Bool,
    ) -> Bool {
        if let Some(tx) = REOPEN.get() {
            let _ = tx.unbounded_send(Command::Open);
        }
        Bool::YES
    }

    unsafe extern "C-unwind" fn keep_running(
        _this: &AnyObject,
        _sel: Sel,
        _app: &AnyObject,
    ) -> Bool {
        Bool::NO
    }

    let Some(cls) = AnyClass::get(c"WinitApplicationDelegate") else {
        return;
    };
    let cls = (cls as *const AnyClass).cast_mut();
    let reopen = reopen as unsafe extern "C-unwind" fn(_, _, _, _) -> _;
    let keep_running = keep_running as unsafe extern "C-unwind" fn(_, _, _) -> _;
    unsafe {
        let _ = ffi::class_addMethod(
            cls,
            sel!(applicationShouldHandleReopen:hasVisibleWindows:),
            reopen.__imp(),
            c"B@:@B".as_ptr(),
        );
        let _ = ffi::class_addMethod(
            cls,
            sel!(applicationShouldTerminateAfterLastWindowClosed:),
            keep_running.__imp(),
            c"B@:@".as_ptr(),
        );
    }
}

#[cfg(target_os = "macos")]
struct MacTray {
    icon: tray_icon::TrayIcon,
    pause: tray_icon::menu::MenuItem,
    mode: Mode,
    paused: bool,
    dark: bool,
}

#[cfg(target_os = "macos")]
impl MacTray {
    fn new(tx: futures_channel::mpsc::UnboundedSender<Command>) -> Result<Self, String> {
        use tray_icon::menu::{Menu, MenuEvent, MenuItem};

        let open = MenuItem::new("Open", true, None);
        let pair = MenuItem::new("Pair with hub...", true, None);
        let pause = MenuItem::new("Pause", true, None);
        let stop = MenuItem::new("Stop sync", true, None);
        let quit = MenuItem::new("Quit", true, None);
        let menu = Menu::new();
        menu.append(&open).map_err(|error| error.to_string())?;
        menu.append(&pair).map_err(|error| error.to_string())?;
        menu.append(&pause).map_err(|error| error.to_string())?;
        menu.append(&stop).map_err(|error| error.to_string())?;
        menu.append(&quit).map_err(|error| error.to_string())?;

        let dark = dark_menu_bar();
        let icon = tray_icon::TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip("sinkd")
            .with_icon(mac_icon(Mode::Offline, dark)?)
            .build()
            .map_err(|error| error.to_string())?;

        let ids = [
            (open.id().clone(), Command::Open),
            (pair.id().clone(), Command::Pair),
            (pause.id().clone(), Command::Pause),
            (stop.id().clone(), Command::Stop),
            (quit.id().clone(), Command::Quit),
        ];
        std::thread::spawn(move || loop {
            while let Ok(event) = MenuEvent::receiver().try_recv() {
                if let Some((_, command)) = ids.iter().find(|(id, _)| id == &event.id) {
                    let _ = tx.unbounded_send(command.clone());
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        });

        Ok(Self {
            icon,
            pause,
            mode: Mode::Offline,
            paused: false,
            dark,
        })
    }

    fn set(&mut self, mode: Mode, paused: bool) {
        let dark = dark_menu_bar();
        if paused != self.paused {
            self.pause.set_text(if paused { "Resume" } else { "Pause" });
            self.paused = paused;
        }
        if mode != self.mode || dark != self.dark {
            if let Ok(icon) = mac_icon(mode, dark) {
                let _ = self.icon.set_icon(Some(icon));
            }
            self.mode = mode;
            self.dark = dark;
        }
    }
}

#[cfg(target_os = "macos")]
fn dark_menu_bar() -> bool {
    std::process::Command::new("defaults")
        .args(["read", "-g", "AppleInterfaceStyle"])
        .output()
        .map(|out| String::from_utf8_lossy(&out.stdout).contains("Dark"))
        .unwrap_or(false)
}

#[cfg(target_os = "macos")]
fn mac_icon(mode: Mode, dark: bool) -> Result<tray_icon::Icon, String> {
    let png = if dark {
        include_bytes!("../assets/brand/tray-white.png").as_slice()
    } else {
        include_bytes!("../assets/brand/tray-black.png").as_slice()
    };
    let image = image::load_from_memory(png)
        .map_err(|error| error.to_string())?
        .to_rgba8();
    let (width, height) = image.dimensions();
    let mut pixels = image.into_raw();
    if let Some((red, green, blue)) = badge(mode) {
        stamp(&mut pixels, width, height, red, green, blue);
    }
    tray_icon::Icon::from_rgba_with_scale(pixels, width, height, 2.0)
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    #[cfg(target_os = "linux")]
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn an_error_paints_a_dot_and_idle_does_not() {
        let png = include_bytes!("../assets/brand/22.png");
        let error = pixmap(Mode::Error, png).expect("png");
        let idle = pixmap(Mode::Idle, png).expect("png");
        assert_eq!(error.width, 22);
        let painted = |icon: &ksni::Icon| {
            icon.data
                .as_chunks::<4>()
                .0
                .iter()
                .any(|pixel| pixel[1] == 0xe0 && pixel[2] == 0x7a && pixel[3] == 0x6a)
        };
        assert!(painted(&error));
        assert!(!painted(&idle));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn tray_icons_are_square_and_keep_alpha() {
        for png in [
            include_bytes!("../assets/brand/tray-black.png").as_slice(),
            include_bytes!("../assets/brand/tray-white.png").as_slice(),
        ] {
            let image = image::load_from_memory(png).expect("png").to_rgba8();
            assert_eq!(image.dimensions(), (44, 44));
            assert!(image.pixels().any(|pixel| pixel[3] == 0));
            assert!(image.pixels().any(|pixel| pixel[3] > 0));
        }
    }
}
