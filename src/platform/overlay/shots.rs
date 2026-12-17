//! Screenshots of the panel without a window: an `#[ignore]`d test that
//! lays out a `Panel` from a fixture model and paints it through the real
//! `view.rs` code into a software Direct2D target over a WIC bitmap, then
//! writes PNGs. No window, capture or encoder, and no GPU.
//!
//! ```text
//! REVERIE_UI_SHOTS=C:\some\folder cargo test --lib overlay_screenshots -- --ignored
//! ```
//!
//! Each scene is written at 100% and 150% scaling (`<scene>@100.png`,
//! `<scene>@150.png`), and, where a dropdown list or tooltip is open, a
//! 3x nearest-neighbour enlargement of the area around it at each scaling
//! (`<scene>@100-zoom.png`), to judge its shadow pixel by pixel.

use std::path::{Path, PathBuf};
use std::time::Duration;

use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatPng, IWICBitmap, IWICBitmapSource, IWICImagingFactory,
    WICBitmapEncoderNoCache, WICBitmapInterpolationModeNearestNeighbor, WICRect,
};
use windows::Win32::Foundation::GENERIC_WRITE;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::core::{GUID, HSTRING, Interface};

use super::feedback_form::Part;
use super::format::{VK_DOWN, VK_RETURN, VK_TAB, VK_UP};
use super::panel::{DeviceKind, Effect, Id, Panel, Select, Tab};
use super::render::Renderer;
use super::theme::{PANEL_HEIGHT, PANEL_WIDTH, Rect};
use super::thumbnails::Thumbnails;
use super::view::Kind;
use super::{Action, AudioDevices, Model, StorageInfo, test_model, test_release};
use crate::config::Config;
use crate::feedback::{MSG_NETWORK, Outcome, SystemInfo};
use crate::media::VideoCodec;
use crate::platform::audio::AudioDevice;
use crate::update::{CheckOutcome, Release, UpdateState};

fn model() -> Model {
    let device = |i: usize, name: &str| AudioDevice { id: format!("{{dev-{i}}}"), name: name.into(), is_default: i == 0 };
    let mut outputs = vec![
        device(0, "Speakers (Realtek(R) Audio)"),
        device(1, "Headphones (Arctis Nova Pro Wireless)"),
        device(2, "DELL U2723QE (NVIDIA High Definition Audio)"),
    ];
    for i in 3..20 {
        outputs.push(device(i, &format!("Virtual Output {i} (VB-Audio Voicemeeter VAIO)")));
    }
    Model {
        buffered: Duration::from_secs(60),
        buffer_max: Duration::from_secs(60),
        buffer_bytes: 1_400_000_000,
        capture_label: "2560x1440".into(),
        capture_size: Some((2560, 1440)),
        game: Some("Destiny 2".into()),
        clips_bytes: 48_200_000_000,
        storage: StorageInfo {
            running: true,
            on_disk: true,
            size_bytes: 2_400_000_000,
            ..Default::default()
        },
        audio_devices: AudioDevices { outputs, inputs: vec![device(0, "Microphone (Elgato Wave:3)")] },
        ..test_model(Config::default())
    }
}

fn release() -> Release {
    test_release("0.4.5")
}

fn rect_of(p: &Panel, id: Id) -> Rect {
    p.items.iter().find(|i| i.id == Some(id)).map(|i| i.rect).unwrap_or_else(|| panic!("{id:?} is not on screen"))
}

fn center(r: Rect) -> (f32, f32) {
    (r.x + r.w / 2.0, r.center_y())
}

fn click(p: &mut Panel, text: &super::render::Text, id: Id) {
    let (x, y) = center(rect_of(p, id));
    p.mouse_move(x, y);
    p.mouse_down(x, y);
    p.mouse_up(x, y);
    p.relayout(text);
}

fn press(p: &mut Panel, text: &super::render::Text, id: Id) {
    let (x, y) = center(rect_of(p, id));
    p.mouse_move(x, y);
    p.mouse_down(x, y);
    p.relayout(text);
}

/// Opens the menu from the keyboard: focus on the gear, then Down.
fn menu_by_keyboard(p: &mut Panel, text: &super::render::Text) {
    p.focus = Some(Id::Select(Select::Menu));
    p.key_down(VK_DOWN, Default::default());
    p.relayout(text);
}

fn hover(p: &mut Panel, text: &super::render::Text, id: Id) {
    let (x, y) = center(rect_of(p, id));
    p.mouse_move(x, y);
    p.relayout(text);
}

/// What a scene does to the panel before it is painted.
type Setup = fn(&mut Panel, &super::render::Text);

/// The Settings tab scrolled to its end, where the chime volume is, with
/// the volume at `volume`.
fn chime_row(p: &mut Panel, text: &super::render::Text, volume: u8) {
    p.model.settings.notice.volume = volume;
    p.tab = Tab::Settings;
    p.scroll[Tab::Settings.index()] = f32::MAX;
    p.relayout(text);
}

/// The chime row at 67%, the focus `presses` Tabs on from the saved
/// notice: the mute button, the slider, then Test.
fn chime_tab(p: &mut Panel, text: &super::render::Text, presses: usize) {
    chime_row(p, text, 67);
    p.focus = Some(Id::Select(Select::Notice));
    for _ in 0..presses {
        p.key_down(VK_TAB, Default::default());
    }
    p.relayout(text);
}

/// The pointer on the volume slider's thumb.
fn volume_thumb(p: &Panel) -> (f32, f32) {
    let r = rect_of(p, Id::Volume);
    (super::view::slider_x(r, p.settings().notice.volume), r.center_y())
}

/// The settings menu after a check that failed for a reason too long for
/// its row.
fn long_check_failure(p: &mut Panel, text: &super::render::Text) {
    let reason = "the update feed points somewhere other than Reverie's GitHub releases";
    open_menu(p, text);
    p.set_model(with_update(|u| u.checking = true));
    p.set_model(with_update(|u| u.last_check = Some(CheckOutcome::Failed(reason.into()))));
    p.relayout(text);
}

fn open_menu(p: &mut Panel, text: &super::render::Text) {
    click(p, text, Id::Select(Select::Menu));
}

fn with_update(f: impl FnOnce(&mut UpdateState)) -> Model {
    let mut m = model();
    f(&mut m.update);
    m
}

/// Opens the feedback form, with fixed system details.
fn open_feedback(p: &mut Panel, text: &super::render::Text) {
    p.feedback.read_system = |_| SystemInfo {
        os: "Windows 11 26300.7019".into(),
        gpu: "NVIDIA GeForce RTX 5090".into(),
        display: Some((2560, 1440, 240)),
    };
    click(p, text, Id::Feedback);
}

/// Types `s` key by key; new lines with Enter.
fn type_in(p: &mut Panel, text: &super::render::Text, s: &str) {
    for c in s.chars() {
        if c == '\n' {
            p.key_down(VK_RETURN, Default::default());
        } else {
            p.char_input(c);
        }
    }
    p.relayout(text);
}

const BUG: &str = "Saved a clip with Alt+F10 right after a match ended, and the clip has no sound at all, \
                   neither the game nor my microphone.\n\nWhat I expected: the last minute with both tracks, \
                   like every other time. It happened twice tonight, both times right after alt-tabbing back \
                   into the game.";

/// Types the bug report and sends it, and finishes the send with `outcome`.
fn sent_with(p: &mut Panel, text: &super::render::Text, outcome: Option<Outcome>) {
    open_feedback(p, text);
    type_in(p, text, BUG);
    let effects = p.key_down(VK_RETURN, super::format::Mods { ctrl: true, ..Default::default() }).unwrap_or_default();
    let started = effects.into_iter().find_map(|e| match e {
        Effect::Send(Action::SendReport { id, started, report }) => Some((id, started, report.text)),
        _ => None,
    });
    // The app's side: the send began, and finished with `outcome`.
    if let (Some(o), Some((id, started, sent))) = (outcome, started) {
        let mut m = p.model.clone();
        super::app_send(&mut m, id, started, &sent, Some(o));
        p.set_model(m);
        p.tick();
    }
    p.relayout(text);
}

fn long_text(units: usize) -> String {
    let para = "The replay buffer dropped frames during a long session, and the saved clip stutters every few seconds. ";
    para.repeat(units / para.len() + 1)[..units].to_string()
}

fn scenes() -> Vec<(&'static str, Setup)> {
    vec![
        ("feedback-tooltip", |p, t| hover(p, t, Id::Feedback)),
        ("feedback-empty", |p, t| open_feedback(p, t)),
        ("feedback-kind-feedback", |p, t| {
            open_feedback(p, t);
            click(p, t, Id::Form(Part::Feedback));
        }),
        ("feedback-details", |p, t| {
            open_feedback(p, t);
            type_in(p, t, "The clip had no sound.");
            click(p, t, Id::Form(Part::Details));
        }),
        ("feedback-selection", |p, t| {
            open_feedback(p, t);
            type_in(p, t, BUG);
            let shift = super::format::Mods { shift: true, ..Default::default() };
            for _ in 0..2 {
                p.key_down(VK_UP, shift);
                p.relayout(t);
            }
        }),
        ("feedback-keyboard-send", |p, t| {
            open_feedback(p, t);
            type_in(p, t, "The clip had no sound.");
            for _ in 0..3 {
                p.key_down(VK_TAB, Default::default());
                p.relayout(t);
            }
        }),
        ("feedback-sending", |p, t| sent_with(p, t, None)),
        ("feedback-sent", |p, t| sent_with(p, t, Some(Outcome::Sent { number: Some(123) }))),
        ("feedback-failed", |p, t| sent_with(p, t, Some(Outcome::Failed(MSG_NETWORK.into())))),
        ("feedback-long", |p, t| {
            open_feedback(p, t);
            p.form_paste(&long_text(3712));
            p.relayout(t);
        }),
        ("feedback-limit", |p, t| {
            open_feedback(p, t);
            p.form_paste(&long_text(5000));
            p.relayout(t);
            p.char_input('x');
            p.relayout(t);
        }),
        ("feedback-update-header", |p, t| {
            p.set_model(with_update(|u| u.available = Some(release())));
            p.relayout(t);
            open_feedback(p, t);
        }),
        ("menu-autostart-off", |p, t| open_menu(p, t)),
        ("menu-autostart-on", |p, t| {
            p.model.autostart = true;
            open_menu(p, t);
        }),
        ("menu-autostart-hover", |p, t| {
            open_menu(p, t);
            hover(p, t, Id::Choice(Select::Menu, 0));
        }),
        ("menu-autostart-on-hover", |p, t| {
            p.model.autostart = true;
            open_menu(p, t);
            hover(p, t, Id::Choice(Select::Menu, 0));
        }),
        ("menu-autostart-pressed", |p, t| {
            open_menu(p, t);
            press(p, t, Id::Choice(Select::Menu, 0));
        }),
        ("menu-autostart-on-pressed", |p, t| {
            p.model.autostart = true;
            open_menu(p, t);
            press(p, t, Id::Choice(Select::Menu, 0));
        }),
        ("menu-keyboard-autostart-on", |p, t| {
            p.model.autostart = true;
            menu_by_keyboard(p, t);
        }),
        ("menu-keyboard-down", |p, t| {
            menu_by_keyboard(p, t);
            p.key_down(VK_DOWN, Default::default());
            p.relayout(t);
        }),
        ("menu-check-hover", |p, t| {
            open_menu(p, t);
            hover(p, t, Id::Choice(Select::Menu, 2));
        }),
        ("menu-found-under-pointer", |p, t| {
            // "Check for updates" clicked, then the check finds 0.4.5 while
            // the pointer is still on the row.
            open_menu(p, t);
            click(p, t, Id::Choice(Select::Menu, 2));
            p.set_model(with_update(|u| u.checking = true));
            p.set_model(with_update(|u| u.available = Some(release())));
            p.relayout(t);
        }),
        ("menu-install-error", |p, t| {
            p.set_model(with_update(|u| {
                u.available = Some(release());
                u.install_error = Some("Reverie's folder can't be written to".into());
            }));
            p.relayout(t);
            open_menu(p, t);
        }),
        ("menu-checking", |p, t| {
            open_menu(p, t);
            p.set_model(with_update(|u| u.checking = true));
            p.relayout(t);
        }),
        ("menu-up-to-date", |p, t| {
            open_menu(p, t);
            p.set_model(with_update(|u| u.checking = true));
            p.set_model(with_update(|u| u.last_check = Some(CheckOutcome::UpToDate)));
            p.relayout(t);
        }),
        ("menu-check-failed", |p, t| {
            open_menu(p, t);
            p.set_model(with_update(|u| u.checking = true));
            p.set_model(with_update(|u| u.last_check = Some(CheckOutcome::Failed("couldn't reach GitHub".into()))));
            p.relayout(t);
        }),
        // Cut short in its row, and whole under the list while the row is
        // highlighted.
        ("menu-check-failed-long", |p, t| long_check_failure(p, t)),
        ("menu-check-failed-long-hover", |p, t| {
            long_check_failure(p, t);
            hover(p, t, Id::Choice(Select::Menu, 2));
        }),
        ("menu-update-found", |p, t| {
            p.set_model(with_update(|u| u.available = Some(release())));
            p.relayout(t);
            open_menu(p, t);
        }),
        ("menu-update-recording", |p, t| {
            let mut m = with_update(|u| u.available = Some(release()));
            m.recording = Some(Duration::from_secs(754));
            p.set_model(m);
            p.relayout(t);
            open_menu(p, t);
        }),
        ("menu-downloading", |p, t| {
            p.set_model(with_update(|u| {
                u.available = Some(release());
                u.downloading = true;
            }));
            p.relayout(t);
            open_menu(p, t);
        }),
        ("header-update", |p, t| {
            p.set_model(with_update(|u| u.available = Some(release())));
            p.relayout(t);
        }),
        ("header-update-hover", |p, t| {
            p.set_model(with_update(|u| u.available = Some(release())));
            p.relayout(t);
            hover(p, t, Id::UpdateButton);
        }),
        ("header-install-error-hover", |p, t| {
            p.set_model(with_update(|u| {
                u.available = Some(release());
                u.install_error = Some("Reverie's folder can't be written to".into());
            }));
            p.relayout(t);
            hover(p, t, Id::UpdateButton);
        }),
        ("header-update-recording", |p, t| {
            let mut m = with_update(|u| u.available = Some(release()));
            m.recording = Some(Duration::from_secs(754));
            p.set_model(m);
            p.relayout(t);
        }),
        ("header-downloading", |p, t| {
            p.set_model(with_update(|u| {
                u.available = Some(release());
                u.downloading = true;
            }));
            p.relayout(t);
        }),
        ("tooltip-gear", |p, t| hover(p, t, Id::Select(Select::Menu))),
        ("settings-quality-open", |p, t| {
            p.tab = Tab::Settings;
            p.relayout(t);
            click(p, t, Id::Select(Select::Quality));
        }),
        // Each option's estimate follows the replay length.
        ("settings-quality-open-long-replay", |p, t| {
            p.model.settings.replay.seconds = 210;
            p.tab = Tab::Settings;
            p.relayout(t);
            click(p, t, Id::Select(Select::Quality));
        }),
        // Before capture knows its size: 1440p120's figures, said so. With
        // the longest replay, the widest these rows get.
        ("settings-quality-open-no-capture", |p, t| {
            p.model.capture_size = None;
            p.model.settings.replay.seconds = 29 * 60 + 59;
            p.tab = Tab::Settings;
            p.relayout(t);
            click(p, t, Id::Select(Select::Quality));
        }),
        // AV1 set, but the GPU encodes H.264 (no AV1, and HEVC failed to
        // start): H.264's sizes.
        ("settings-quality-open-h264-fallback", |p, t| {
            p.model.codec_fallback = Some((VideoCodec::Av1, VideoCodec::H264));
            p.model.capture_label = "2560x1440 \u{b7} encoding H.264".into();
            p.tab = Tab::Settings;
            p.relayout(t);
            click(p, t, Id::Select(Select::Quality));
        }),
        ("settings-codec-open", |p, t| {
            p.tab = Tab::Settings;
            p.relayout(t);
            click(p, t, Id::Select(Select::Codec));
        }),
        ("settings-device-scrolls", |p, t| {
            p.tab = Tab::Settings;
            p.relayout(t);
            click(p, t, Id::Select(Select::Device(DeviceKind::System)));
        }),
        ("settings-quality-tooltip", |p, t| {
            p.tab = Tab::Settings;
            p.relayout(t);
            hover(p, t, Id::QualityInfo);
        }),
        // The maximum bitrate. The fixture captures 1440p at 120 fps, where
        // Auto picks 300 Mbps.
        ("settings-max-auto", |p, t| {
            p.tab = Tab::Settings;
            p.relayout(t);
        }),
        ("settings-max-open", |p, t| {
            p.tab = Tab::Settings;
            p.relayout(t);
            click(p, t, Id::Select(Select::MaxBitrate));
        }),
        ("settings-max-fixed", |p, t| {
            p.tab = Tab::Settings;
            p.model.settings.video.max_mbps = Some(200);
            p.relayout(t);
        }),
        // A number set in reverie.toml (or kept from 0.4.6) is listed in
        // order while it is the one in use.
        ("settings-max-hand-set-open", |p, t| {
            p.tab = Tab::Settings;
            p.model.settings.video.max_mbps = Some(250);
            p.relayout(t);
            click(p, t, Id::Select(Select::MaxBitrate));
        }),
        ("settings-max-size-unknown", |p, t| {
            p.tab = Tab::Settings;
            p.model.capture_size = None;
            p.model.capture_label = "Starting capture".into();
            p.relayout(t);
        }),
        // The chime volume slider, at the default (67%) unless named.
        ("settings-chime-rest", |p, t| chime_row(p, t, 67)),
        ("settings-chime-hover", |p, t| {
            chime_row(p, t, 67);
            let (x, y) = volume_thumb(p);
            p.mouse_move(x, y);
            p.relayout(t);
        }),
        // Taken by the thumb and dragged down to 40%, the button still held.
        ("settings-chime-dragging", |p, t| {
            chime_row(p, t, 67);
            let (x, y) = volume_thumb(p);
            p.mouse_move(x, y);
            p.mouse_down(x, y);
            let to = super::view::slider_x(rect_of(p, Id::Volume), 40);
            p.mouse_move(to, y);
        }),
        // At 0: "Off", the muted speaker, and Test dimmed (nothing to
        // play); the slider still works.
        ("settings-chime-off", |p, t| chime_row(p, t, 0)),
        ("settings-chime-max", |p, t| chime_row(p, t, 100)),
        // Reached with Tab from the saved notice, past the mute button: the
        // focus ring.
        ("settings-chime-keyboard", |p, t| chime_tab(p, t, 2)),
        // `notice.sound = false` in reverie.toml: muted, the slider dimmed
        // at its kept value, Test dimmed.
        ("settings-chime-disabled", |p, t| {
            p.model.settings.notice.sound = false;
            chime_row(p, t, 67);
        }),
        // The mute button and Test.
        ("settings-chime-mute-hover", |p, t| {
            chime_row(p, t, 67);
            hover(p, t, Id::Mute);
        }),
        // Just clicked: muted, the pointer still on the button.
        ("settings-chime-muted", |p, t| {
            chime_row(p, t, 67);
            click(p, t, Id::Mute);
        }),
        ("settings-chime-mute-keyboard", |p, t| chime_tab(p, t, 1)),
        ("settings-chime-test-hover", |p, t| {
            chime_row(p, t, 67);
            hover(p, t, Id::TestChime);
        }),
        ("settings-chime-test-keyboard", |p, t| chime_tab(p, t, 3)),
    ]
}

/// The floating surface to enlarge: an open list, else a tooltip.
fn floating(p: &Panel) -> Option<Rect> {
    let list = p.items.iter().find(|i| matches!(i.kind, Kind::Popover { .. }));
    let tip = p.items.iter().find(|i| matches!(i.kind, Kind::Tooltip { .. }));
    list.or(tip).map(|i| i.rect)
}

fn save_png(wic: &IWICImagingFactory, source: &IWICBitmapSource, path: &Path) -> windows::core::Result<()> {
    unsafe {
        let stream = wic.CreateStream()?;
        stream.InitializeFromFilename(&HSTRING::from(path.as_os_str()), GENERIC_WRITE.0)?;
        let encoder = wic.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
        encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let mut frame = None;
        encoder.CreateNewFrame(&mut frame, std::ptr::null_mut())?;
        let frame = frame.expect("a PNG frame");
        frame.Initialize(None)?;
        let (mut w, mut h) = (0, 0);
        source.GetSize(&mut w, &mut h)?;
        frame.SetSize(w, h)?;
        // Opaque pixels: premultiplied and straight are the same.
        let mut format: GUID = windows::Win32::Graphics::Imaging::GUID_WICPixelFormat32bppBGRA;
        frame.SetPixelFormat(&mut format)?;
        frame.WriteSource(source, std::ptr::null())?;
        frame.Commit()?;
        encoder.Commit()?;
    }
    Ok(())
}

/// `r` (DIPs) plus `margin` around it, at `scale`, enlarged 3x. With
/// `levels`, greys from 24 to 60 are stretched to the full range, so
/// steps of one grey level in a shadow show as clear bands.
fn save_zoom(
    wic: &IWICImagingFactory,
    bitmap: &IWICBitmap,
    r: Rect,
    scale: f32,
    levels: bool,
    path: &Path,
) -> windows::core::Result<()> {
    let (mut bw, mut bh) = (0u32, 0u32);
    unsafe { bitmap.GetSize(&mut bw, &mut bh)? };
    let margin = 40.0;
    let x0 = (((r.x - margin) * scale).floor().max(0.0)) as i32;
    let y0 = (((r.y - margin) * scale).floor().max(0.0)) as i32;
    let x1 = (((r.right() + margin) * scale).ceil() as i32).min(bw as i32);
    let y1 = (((r.bottom() + margin) * scale).ceil() as i32).min(bh as i32);
    let crop = WICRect { X: x0, Y: y0, Width: x1 - x0, Height: y1 - y0 };
    let (w, h) = (crop.Width as u32, crop.Height as u32);
    let mut pixels = vec![0u8; (4 * w * h) as usize];
    unsafe { bitmap.CopyPixels(&crop, 4 * w, &mut pixels)? };
    if levels {
        for px in pixels.chunks_mut(4) {
            for c in &mut px[..3] {
                *c = ((*c as f32 - 24.0) * 255.0 / 36.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    unsafe {
        let copy = wic.CreateBitmapFromMemory(
            w,
            h,
            &windows::Win32::Graphics::Imaging::GUID_WICPixelFormat32bppPBGRA,
            4 * w,
            &pixels,
        )?;
        let scaler = wic.CreateBitmapScaler()?;
        scaler.Initialize(&copy, w * 3, h * 3, WICBitmapInterpolationModeNearestNeighbor)?;
        save_png(wic, &scaler.cast()?, path)
    }
}

/// Grey levels (the green channel) of the pixels from (`x0`, `y0`) up to,
/// not including, (`x1`, `y1`), row by row, within the bitmap: a column or
/// a row, for a shadow's falloff.
fn greys(bitmap: &IWICBitmap, (x0, y0): (u32, u32), (x1, y1): (u32, u32)) -> Vec<u8> {
    let (mut bw, mut bh) = (0u32, 0u32);
    unsafe { bitmap.GetSize(&mut bw, &mut bh).unwrap() };
    let (x1, y1) = (x1.min(bw), y1.min(bh));
    if x1 <= x0 || y1 <= y0 {
        return Vec::new();
    }
    let (w, h) = (x1 - x0, y1 - y0);
    let rect = WICRect { X: x0 as i32, Y: y0 as i32, Width: w as i32, Height: h as i32 };
    let mut buf = vec![0u8; (4 * w * h) as usize];
    unsafe { bitmap.CopyPixels(&rect, 4 * w, &mut buf).unwrap() };
    buf.chunks(4).map(|px| px[1]).collect()
}

#[test]
#[ignore = "writes PNGs; run by name with REVERIE_UI_SHOTS set"]
fn overlay_screenshots() {
    let dir = PathBuf::from(std::env::var_os("REVERIE_UI_SHOTS").expect("set REVERIE_UI_SHOTS to the folder for the PNGs"));
    std::fs::create_dir_all(&dir).unwrap();
    super::ensure_com();
    let wic: IWICImagingFactory = unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }.unwrap();
    for (name, setup) in scenes() {
        for (percent, dpi) in [(100, 96), (150, 144)] {
            let scale = dpi as f32 / 96.0;
            let renderer = Renderer::new(dpi).unwrap();
            let text = &renderer.text;
            let mut panel = Panel::new(model(), (PANEL_WIDTH, PANEL_HEIGHT), super::SYSTEM);
            panel.relayout(text);
            setup(&mut panel, text);
            panel.relayout(text);
            let (pw, ph) = ((PANEL_WIDTH * scale).round() as u32, (PANEL_HEIGHT * scale).round() as u32);
            let (target, bitmap) = renderer.offscreen(&wic, pw, ph).unwrap();
            let mut thumbs = Thumbnails::new().unwrap();
            thumbs.begin_frame();
            target.begin();
            panel.paint(&target, text, &mut thumbs);
            unsafe { target.rt.EndDraw(None, None) }.unwrap();
            drop(target);
            save_png(&wic, &bitmap.cast().unwrap(), &dir.join(format!("{name}@{percent}.png"))).unwrap();
            if let Some(r) = floating(&panel) {
                save_zoom(&wic, &bitmap, r, scale, false, &dir.join(format!("{name}@{percent}-zoom.png"))).unwrap();
                save_zoom(&wic, &bitmap, r, scale, true, &dir.join(format!("{name}@{percent}-levels.png"))).unwrap();
                // The falloff below the surface's middle and beside its
                // left edge, in device pixels from the edge outwards.
                let s = |v: f32| (v * scale).round() as u32;
                let mid_x = s(r.x + r.w / 2.0);
                let mid_y = s(r.y + r.h / 2.0);
                let below = greys(&bitmap, (mid_x, s(r.bottom()) - 2), (mid_x + 1, s(r.bottom() + 40.0)));
                let left = greys(&bitmap, (s(r.x - 40.0), mid_y), (s(r.x) + 2, mid_y + 1));
                println!("{name}@{percent}: below {below:?}");
                println!("{name}@{percent}: left (outside to edge) {left:?}");
            }
        }
    }
}
