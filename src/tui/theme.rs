// Palette IDs are also the xterm-256 fallbacks for each role.
use super::screen::Style;

pub const BASE: u8 = 234;
pub const PANEL: u8 = 235;
pub const FIELD: u8 = 236;
pub const TRACK: u8 = 237;
pub const BUTTON: u8 = 239;
pub const FAINT: u8 = 245;
pub const MUTED: u8 = 248;
pub const INK: u8 = 255;
pub const DARK: u8 = 233;
pub const ACCENT: u8 = 75;
/// Reserved for things that need attention.
pub const HOT: u8 = 215;
pub const FOCUS: u8 = 24;

pub const fn text(fg: u8, bg: u8) -> Style {
    Style::new().fg(fg).bg(bg)
}

pub fn rgb(index: u8) -> Option<u32> {
    Some(match index {
        BASE => 0x16181c,
        PANEL => 0x1f2228,
        FIELD => 0x282c34,
        TRACK => 0x383e48,
        BUTTON => 0x414854,
        FAINT => 0x8a909b,
        MUTED => 0xa3a8b2,
        INK => 0xf0f1f3,
        DARK => 0x0d1218,
        ACCENT => 0x63b0ff,
        HOT => 0xffa24d,
        FOCUS => 0x263c54,
        _ => return None,
    })
}
