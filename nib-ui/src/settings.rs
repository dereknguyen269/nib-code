//! User settings, persisted as JSON at `~/Library/Application Support/Nib/`
//! or `$XDG_CONFIG_HOME/nib/` elsewhere.
use crate::safety;
use serde_json::{json, Value};
use std::fs;
use std::io::Write;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Theme {
    Dark,
    Light,
}

impl Theme {
    fn key(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }

    fn from_str(s: &str) -> Option<Self> {
        match s {
            "dark" => Some(Theme::Dark),
            "light" => Some(Theme::Light),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FontFamily {
    JetBrainsMono,
    Menlo,
    Monaco,
}

impl FontFamily {
    pub fn name(self) -> &'static str {
        match self {
            Self::JetBrainsMono => "JetBrains Mono",
            Self::Menlo => "Menlo",
            Self::Monaco => "Monaco",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        [Self::JetBrainsMono, Self::Menlo, Self::Monaco]
            .into_iter()
            .find(|font| font.name().eq_ignore_ascii_case(name))
    }
}

pub const MIN_FONT_SIZE: f32 = 10.0;
pub const MAX_FONT_SIZE: f32 = 32.0;
pub const DEFAULT_FONT_SIZE: f32 = 14.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    pub font_size: f32,
    pub theme: Theme,
    pub follow_system_theme: bool,
    pub font_family: FontFamily,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            font_size: DEFAULT_FONT_SIZE,
            theme: Theme::Dark,
            follow_system_theme: false,
            font_family: FontFamily::JetBrainsMono,
        }
    }
}

impl Settings {
    pub fn config_path() -> PathBuf {
        safety::support_dir().join("settings.json")
    }

    /// Load settings; a missing or malformed file yields defaults.
    pub fn load() -> Self {
        let Ok(text) = fs::read_to_string(Self::config_path()) else {
            return Self::default();
        };
        Self::parse(&text)
    }

    pub fn parse(text: &str) -> Self {
        let Ok(value) = serde_json::from_str::<Value>(text) else {
            return Self::default();
        };
        let mut settings = Self::default();
        if let Some(size) = value["font_size"].as_f64() {
            settings.font_size = size.clamp(MIN_FONT_SIZE.into(), MAX_FONT_SIZE.into()) as f32;
        }
        if let Some(theme) = value["theme"].as_str().and_then(Theme::from_str) {
            settings.theme = theme;
        }
        settings.follow_system_theme = value["follow_system_theme"].as_bool().unwrap_or(false);
        if let Some(font) = value["font_family"]
            .as_str()
            .and_then(FontFamily::from_name)
        {
            settings.font_family = font;
        }
        settings
    }

    fn to_json(self) -> String {
        let value = json!({
            "font_family": self.font_family.name(),
            "font_size": self.font_size,
            "theme": self.theme.key(),
            "follow_system_theme": self.follow_system_theme,
        });
        format!("{value:#}\n")
    }

    pub fn save(&self) -> std::io::Result<()> {
        safety::atomic_write_private(&Self::config_path(), |file| {
            file.write_all(self.to_json().as_bytes())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let s = Settings {
            font_size: 19.0,
            theme: Theme::Light,
            follow_system_theme: true,
            font_family: FontFamily::Monaco,
        };
        let parsed = Settings::parse(&s.to_json());
        assert_eq!(parsed, s);
    }

    #[test]
    fn defaults_on_garbage() {
        assert_eq!(Settings::parse("not json at all"), Settings::default());
        assert_eq!(
            Settings::parse("{\"font_size\": \"big\", \"theme\": 3}"),
            Settings::default()
        );
    }

    #[test]
    fn clamps_font_size() {
        let s = Settings::parse("{\"font_size\": 200}");
        assert_eq!(s.font_size, MAX_FONT_SIZE);
        let s = Settings::parse("{\"font_size\": 1}");
        assert_eq!(s.font_size, MIN_FONT_SIZE);
    }

    #[test]
    fn defaults_font_family_for_older_settings_and_unknown_names() {
        for text in [
            r#"{"theme":"light","font_size":17}"#,
            r#"{"theme":"light","font_size":17,"font_family":"Unknown"}"#,
        ] {
            assert_eq!(
                Settings::parse(text),
                Settings {
                    font_size: 17.0,
                    theme: Theme::Light,
                    ..Settings::default()
                }
            );
        }
    }

    #[test]
    fn tolerates_extra_keys() {
        let s = Settings::parse(
            "{\n \"theme\" : \"light\",\n \"something_else\": [1,2],\n \"font_size\": 17\n}",
        );
        assert_eq!(s.theme, Theme::Light);
        assert_eq!(s.font_size, 17.0);
    }
}
