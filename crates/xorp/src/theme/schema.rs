//! Zed theme family files (schema v0.2.0), read as they are.
//!
//! Only the colours survive parsing: a value that isn't a colour string Xorp
//! understands is treated as missing, so one bad key never rejects a theme.
//! Keys Xorp ignores (`syntax`, `editor.*`, `background.appearance`) need no
//! special case: they are dropped or kept as unread colours.

use std::collections::HashMap;

use gpui::{Hsla, Rgba};
use serde::Deserialize;
use serde_json::{Map, Value};

pub use super::resolve::Appearance;

/// `#rgb`, `#rgba`, `#rrggbb` or `#rrggbbaa`, in either case.
pub fn parse_color(s: &str) -> Option<Hsla> {
    let digits = s.strip_prefix('#')?;
    if !matches!(digits.len(), 3 | 4 | 6 | 8) || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Rgba::try_from(s).ok().map(Hsla::from)
}

#[derive(Clone, Debug)]
pub struct ThemeFamilyContent {
    pub name: String,
    pub author: Option<String>,
    pub themes: Vec<ThemeContent>,
}

#[derive(Clone, Debug)]
pub struct ThemeContent {
    pub name: String,
    pub appearance: Appearance,
    pub style: StyleContent,
}

#[derive(Clone, Debug, Default)]
pub struct StyleContent {
    /// Every `style` key whose value parsed as a colour.
    pub colors: HashMap<String, Hsla>,
    pub accents: Vec<Option<Hsla>>,
    pub players: Vec<PlayerContent>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PlayerContent {
    pub cursor: Option<Hsla>,
    pub selection: Option<Hsla>,
}

impl StyleContent {
    pub fn get(&self, key: &str) -> Option<Hsla> {
        self.colors.get(key).copied()
    }

    fn from_map(map: Map<String, Value>) -> Self {
        let color = |v: &Value| v.as_str().and_then(parse_color);
        let mut style = Self::default();
        for (key, value) in map {
            match key.as_str() {
                "accents" => {
                    if let Value::Array(items) = &value {
                        style.accents = items.iter().map(color).collect();
                    }
                }
                "players" => {
                    if let Value::Array(items) = &value {
                        style.players = items
                            .iter()
                            .map(|p| PlayerContent {
                                cursor: p.get("cursor").and_then(color),
                                selection: p.get("selection").and_then(color),
                            })
                            .collect();
                    }
                }
                _ => {
                    if let Some(c) = color(&value) {
                        style.colors.insert(key, c);
                    }
                }
            }
        }
        style
    }
}

#[derive(Deserialize)]
struct RawFamily {
    name: String,
    #[serde(default)]
    author: Option<String>,
    themes: Vec<RawTheme>,
}

#[derive(Deserialize)]
struct RawTheme {
    name: String,
    appearance: Appearance,
    #[serde(default)]
    style: Map<String, Value>,
}

/// `json` as strict JSON: Zed reads theme files leniently, so `//` and
/// `/* */` comments and commas before `]` or `}` are dropped, outside
/// strings only. A comment becomes spaces (its newlines kept), so an error
/// still points at the right line.
fn strict_json(json: &str) -> String {
    // Comments out.
    let mut plain = String::with_capacity(json.len());
    let mut chars = json.chars().peekable();
    let mut in_string = false;
    while let Some(c) = chars.next() {
        if in_string {
            plain.push(c);
            match c {
                '\\' => plain.extend(chars.next()),
                '"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match (c, chars.peek()) {
            ('"', _) => {
                in_string = true;
                plain.push(c);
            }
            ('/', Some('/')) => while chars.next_if(|&n| n != '\n').is_some() {},
            ('/', Some('*')) => {
                chars.next();
                plain.push_str("  ");
                let mut star = false;
                for n in chars.by_ref() {
                    plain.push(if n == '\n' { n } else { ' ' });
                    if star && n == '/' {
                        break;
                    }
                    star = n == '*';
                }
            }
            _ => plain.push(c),
        }
    }

    // Trailing commas out.
    let mut out = String::with_capacity(plain.len());
    let mut in_string = false;
    let mut escaped = false;
    for (i, c) in plain.char_indices() {
        if in_string {
            match c {
                _ if escaped => escaped = false,
                '\\' => escaped = true,
                '"' => in_string = false,
                _ => {}
            }
        } else if c == '"' {
            in_string = true;
        } else if c == ',' && plain[i + 1..].trim_start().starts_with([']', '}']) {
            out.push(' ');
            continue;
        }
        out.push(c);
    }
    out
}

/// Parses a Zed theme family file, read as leniently as Zed does (comments,
/// trailing commas). Fails only when the file isn't a family: not JSON, or
/// missing `name`, `themes`, or a theme's `name` or `appearance`.
pub fn parse_family(json: &str) -> Result<ThemeFamilyContent, String> {
    let raw: RawFamily = serde_json::from_str(&strict_json(json)).map_err(|e| e.to_string())?;
    Ok(ThemeFamilyContent {
        name: raw.name,
        author: raw.author,
        themes: raw
            .themes
            .into_iter()
            .map(|t| ThemeContent {
                name: t.name,
                appearance: t.appearance,
                style: StyleContent::from_map(t.style),
            })
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn family(style: &str) -> String {
        format!(
            r#"{{"name": "F", "author": "A", "themes": [
                {{"name": "T", "appearance": "dark", "style": {style}}}
            ]}}"#
        )
    }

    fn style(json: &str) -> StyleContent {
        let mut family = parse_family(&family(json)).expect("family parses");
        family.themes.remove(0).style
    }

    fn rgba(c: Hsla) -> [f32; 4] {
        let c = c.to_rgb();
        [c.r, c.g, c.b, c.a]
    }

    fn close(a: [f32; 4], b: [f32; 4]) -> bool {
        a.iter()
            .zip(b)
            .all(|(x, y)| (x - y).abs() <= 1. / 255. + 1e-4)
    }

    #[test]
    fn parses_color_forms() {
        for s in [
            "#abc",
            "#ABC",
            "#ABCD",
            "#abcd",
            "#aabbcc",
            "#AABBCC",
            "#aabbcc80",
            "#AABBCC80",
        ] {
            assert!(parse_color(s).is_some(), "{s} should parse");
        }
        let c = parse_color("#aabbcc80").unwrap();
        assert!(close(
            rgba(c),
            [170. / 255., 187. / 255., 204. / 255., 128. / 255.]
        ));
        assert!(close(
            rgba(parse_color("#abc").unwrap()),
            rgba(parse_color("#aabbcc").unwrap())
        ));
        for s in ["#zzz", "red", "", "#aabbccdde", "#+ab", "aabbcc"] {
            assert!(parse_color(s).is_none(), "{s:?} should not parse");
        }
    }

    #[test]
    fn bad_values_are_missing_not_fatal() {
        let s = style(r##"{"text": "#nothex", "border": 5, "background": "#112233"}"##);
        assert_eq!(s.get("text"), None);
        assert_eq!(s.get("border"), None);
        assert!(s.get("background").is_some());
    }

    #[test]
    fn reads_accents_and_players() {
        let s = style(
            r##"{"accents": ["#ff0000", null],
                "players": [{"cursor": "#00ff00", "background": "#00ff00", "selection": "#0000ff40"}]}"##,
        );
        assert_eq!(s.accents.len(), 2);
        assert!(close(rgba(s.accents[0].unwrap()), [1., 0., 0., 1.]));
        assert_eq!(s.accents[1], None);
        assert_eq!(s.players.len(), 1);
        assert!(close(rgba(s.players[0].cursor.unwrap()), [0., 1., 0., 1.]));
        assert!(close(
            rgba(s.players[0].selection.unwrap()),
            [0., 0., 1., 64. / 255.]
        ));
    }

    #[test]
    fn ignores_unknown_and_syntax_keys() {
        let s = style(
            r##"{"syntax": {"comment": {"color": "#5c6370", "font_style": "italic"}},
                "editor.background": "#101010",
                "background.appearance": "blurred",
                "background": "#202020"}"##,
        );
        assert!(s.get("background").is_some());
        assert_eq!(s.get("background.appearance"), None);
        assert_eq!(s.get("syntax"), None);
    }

    #[test]
    fn family_fields_are_read() {
        let f = parse_family(&family("{}")).unwrap();
        assert_eq!(f.name, "F");
        assert_eq!(f.author.as_deref(), Some("A"));
        assert_eq!(f.themes[0].name, "T");
        assert_eq!(f.themes[0].appearance, Appearance::Dark);
    }

    #[test]
    fn accepts_comments_and_trailing_commas() {
        let json = r##"// A Zed theme, hand-edited.
            {
                "name": "F", /* the family */
                "themes": [
                    {
                        "name": "T",
                        "appearance": "dark", // for now
                        "style": {
                            "background": "#112233",
                            "accents": ["#ff0000", ],
                        },
                    },
                ],
            }
        "##;
        let f = parse_family(json).expect("lenient JSON parses");
        assert_eq!(f.name, "F");
        assert_eq!(f.themes.len(), 1);
        assert!(f.themes[0].style.get("background").is_some());
        assert_eq!(f.themes[0].style.accents.len(), 1);
    }

    #[test]
    fn comment_markers_inside_strings_are_kept() {
        let json = r##"{
            "name": "F /* not a comment */",
            "author": "https://example.com/a \"quoted\" // still text,]",
            "themes": [{"name": "T, }", "appearance": "light"}]
        }"##;
        let f = parse_family(json).unwrap();
        assert_eq!(f.name, "F /* not a comment */");
        assert_eq!(
            f.author.as_deref(),
            Some(r#"https://example.com/a "quoted" // still text,]"#)
        );
        assert_eq!(f.themes[0].name, "T, }");
    }

    #[test]
    fn rejects_non_family() {
        assert!(parse_family("{}").is_err());
        assert!(parse_family("[1]").is_err());
        assert!(parse_family("not json").is_err());
    }
}
