//! Regenerate with `cargo test --test logo_assets -- --ignored`.

use reverie::icons::{Icon, coverage};
use ico::{IconDir, IconDirEntry, IconImage, ResourceType};
use std::{fs, io};

// The overlay's accent (theme::ACCENT), the brand blue: visible on light
// and dark backgrounds.
const ACCENT: [u8; 3] = [0x19, 0x5e, 0xc5];

/// The mark centred in a square at its full width, as in the `.ico`.
fn svg() -> String {
    let [r, g, b] = ACCENT;
    let [w, h] = Icon::Logo.view_box();
    let side = w.max(h);
    let (x, y) = ((w - side) / 2.0, (h - side) / 2.0);
    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="{x} {y} {side} {side}">
  <path fill="#{r:02x}{g:02x}{b:02x}" fill-rule="evenodd" d="{}"/>
</svg>
"##,
        Icon::Logo.path()
    )
}

fn ico() -> io::Result<Vec<u8>> {
    let [r, g, b] = ACCENT;
    let (segments, view_box) = (Icon::Logo.segments(), Icon::Logo.view_box());
    let mut dir = IconDir::new(ResourceType::Icon);
    for size in [16, 24, 32, 48, 64, 256] {
        let rgba = coverage(&segments, view_box, size as usize)
            .into_iter()
            .flat_map(|a| [r, g, b, a])
            .collect();
        let image = IconImage::from_rgba_data(size, size, rgba);
        dir.add_entry(IconDirEntry::encode(&image)?);
    }
    let mut bytes = Vec::new();
    dir.write(&mut bytes)?;
    Ok(bytes)
}

#[test]
#[ignore = "rewrites the checked-in assets"]
fn regenerate_logo_assets() -> io::Result<()> {
    fs::write("assets/logo.svg", svg())?;
    fs::write("assets/reverie.ico", ico()?)
}

#[test]
fn logo_assets_are_current() -> io::Result<()> {
    let logo = fs::read_to_string("assets/logo.svg")?;
    assert!(
        logo.replace("\r\n", "\n") == svg() && fs::read("assets/reverie.ico")? == ico()?,
        "regenerate the logo with `cargo test --test logo_assets -- --ignored`"
    );
    Ok(())
}
