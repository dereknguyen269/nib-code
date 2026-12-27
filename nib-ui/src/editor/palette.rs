use crate::settings::Theme;
use glyphon::Color;

#[derive(Clone, Copy)]
pub(super) struct Palette {
    pub canvas: [f32; 4],
    pub header: [f32; 4],
    pub sidebar: [f32; 4],
    pub panel: [f32; 4],
    pub input: [f32; 4],
    pub border: [f32; 4],
    pub hover: [f32; 4],
    pub active_line: [f32; 4],
    pub selection: [f32; 4],
    pub accent: [f32; 4],
    pub selected: [f32; 4],
    pub selected_text: Color,
    pub link_hover: Color,
    pub line_number: Color,
    pub git_change: [f32; 4],
    pub git_delete: [f32; 4],
    pub caret: [f32; 4],
    pub scrollbar: [f32; 4],
    pub match_other: [f32; 4],
    pub match_current: [f32; 4],
    pub shadow: [f32; 4],
    pub text: Color,
    pub muted: Color,
    pub accent_text: Color,
    pub dirty: Color,
    pub warning: Color,
}

impl Palette {
    pub fn new(theme: Theme) -> Self {
        let choose = |dark, light| if theme == Theme::Dark { dark } else { light };
        let fill = |dark, light| linear(choose(dark, light));
        let text = |dark, light| {
            let [r, g, b] = rgb(choose(dark, light));
            Color::rgb(r, g, b)
        };

        Self {
            canvas: fill(0x16181d, 0xffffff),
            header: fill(0x16181d, 0xf3f5fa),
            sidebar: fill(0x16181d, 0xf6f7fb),
            panel: fill(0x1d2027, 0xffffff),
            input: fill(0x16181d, 0xffffff),
            border: fill(0x2a2e37, 0xd9dfea),
            hover: fill(0x20232b, 0xe8edf7),
            active_line: fill(0x191c22, 0xf3f6fd),
            selection: fill(0x263750, 0xe6edff),
            accent: fill(0x8ab4ff, 0x4258bf),
            selected: fill(0x262a33, 0xdbe4ff),
            selected_text: text(0xffffff, 0x15275d),
            link_hover: text(0xb5d0ff, 0x203686),
            line_number: text(0x858d9b, 0x606b82),
            git_change: fill(0x74c991, 0x23714a),
            git_delete: fill(0xff9a86, 0xa93833),
            caret: fill(0x8ab4ff, 0x087467),
            scrollbar: fill(0x728099, 0x748199),
            match_other: fill(0x3f3227, 0xffedbf),
            match_current: fill(0x43301e, 0xffe7a9),
            shadow: [
                0.0,
                0.0,
                0.0,
                if theme == Theme::Dark { 0.26 } else { 0.12 },
            ],
            text: text(0xd7dae0, 0x20283d),
            muted: text(0x9aa1ad, 0x56627a),
            accent_text: text(0x8ab4ff, 0x3349a8),
            dirty: text(0x8ab4ff, 0x087467),
            warning: text(0xffb39b, 0x9e3726),
        }
    }
}

fn rgb(hex: u32) -> [u8; 3] {
    [(hex >> 16) as u8, (hex >> 8) as u8, hex as u8]
}

// Rectangles are linear RGB on the sRGB surface. Glyphs take sRGB bytes.
fn linear(hex: u32) -> [f32; 4] {
    let [r, g, b] = rgb(hex).map(|channel| {
        let channel = f32::from(channel) / 255.0;
        if channel <= 0.04045 {
            channel / 12.92
        } else {
            ((channel + 0.055) / 1.055).powf(2.4)
        }
    });
    [r, g, b, 1.0]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn luminance(c: [f32; 4]) -> f32 {
        c[0] * 0.2126 + c[1] * 0.7152 + c[2] * 0.0722
    }

    fn ratio(a: [f32; 4], b: [f32; 4]) -> f32 {
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn scrollbars_have_essential_control_contrast() {
        for theme in [Theme::Light, Theme::Dark] {
            let p = Palette::new(theme);
            assert!(ratio(p.scrollbar, p.canvas) >= 3.0);
            assert!(ratio(p.scrollbar, p.sidebar) >= 3.0);
        }
    }
}
