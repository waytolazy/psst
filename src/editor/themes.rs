//! Syntax themes, built in code from compact palettes and mapped onto
//! TextMate scopes for syntect.

use egui::Color32;
use std::str::FromStr;
use std::sync::{Arc, OnceLock};
use syntect::highlighting::{
    Color, FontStyle, ScopeSelectors, StyleModifier, Theme, ThemeItem, ThemeSettings,
};

/// A theme palette: editor chrome colors plus one color per token category.
struct Palette {
    name: &'static str,
    light: bool,
    bg: u32,
    fg: u32,
    caret: u32,
    selection: u32,
    line_hl: u32,
    gutter: u32,
    gutter_active: u32,
    comment: u32,
    keyword: u32,
    operator: u32,
    punctuation: u32,
    string: u32,
    escape: u32,
    number: u32,
    constant: u32,
    function: u32,
    func_call: u32,
    ty: u32,
    parameter: u32,
    property: u32,
    tag: u32,
    attribute: u32,
    macro_: u32,
    heading: u32,
    link: u32,
    inserted: u32,
    deleted: u32,
    changed: u32,
    invalid: u32,
    /// Comments in italics.
    italic_comments: bool,
    /// Keywords in italics (some themes, e.g. Tokyo Night).
    italic_keywords: bool,
}

const fn rgb(c: u32) -> Color {
    Color { r: (c >> 16) as u8, g: (c >> 8) as u8, b: c as u8, a: 255 }
}

pub(crate) const fn c32(c: u32) -> Color32 {
    Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

const PALETTES: &[Palette] = &[
    // Default: true black, monochrome with brightness steps; faint color only
    // for strings (sage) and comments (cool gray).
    Palette {
        name: "OLED",
        light: false,
        bg: 0x000000,
        fg: 0xd0d0d0,
        caret: 0xffffff,
        selection: 0x2c2c2c,
        line_hl: 0x0b0b0b,
        gutter: 0x464646,
        gutter_active: 0xbdbdbd,
        comment: 0x5f6873,
        keyword: 0xffffff,
        operator: 0x9a9a9a,
        punctuation: 0x7c7c7c,
        string: 0xa7bca0,
        escape: 0xc7d6c1,
        number: 0xe2e2e2,
        constant: 0xe2e2e2,
        function: 0xf4f4f4,
        func_call: 0xe8e8e8,
        ty: 0xececec,
        parameter: 0xc2c2c2,
        property: 0xbababa,
        tag: 0xf4f4f4,
        attribute: 0xa8a8a8,
        macro_: 0xdadada,
        heading: 0xffffff,
        link: 0xa7bca0,
        inserted: 0x8fbf8f,
        deleted: 0xd08080,
        changed: 0xcbb98a,
        invalid: 0xe06c6c,
        italic_comments: true,
        italic_keywords: false,
    },
    Palette {
        name: "Kanagawa",
        light: false,
        bg: 0x1f1f28,
        fg: 0xdcd7ba,
        caret: 0xc8c093,
        selection: 0x2d4f67,
        line_hl: 0x2a2a37,
        gutter: 0x54546d,
        gutter_active: 0xffa066,
        comment: 0x727169,
        keyword: 0x957fb8,
        operator: 0xc0a36e,
        punctuation: 0x9cabca,
        string: 0x98bb6c,
        escape: 0xff9e3b,
        number: 0xd27e99,
        constant: 0xffa066,
        function: 0x7e9cd8,
        func_call: 0x7e9cd8,
        ty: 0x7aa89f,
        parameter: 0xb8b4d0,
        property: 0xe6c384,
        tag: 0x7e9cd8,
        attribute: 0xe6c384,
        macro_: 0xe46876,
        heading: 0x7e9cd8,
        link: 0x7fb4ca,
        inserted: 0x76946a,
        deleted: 0xc34043,
        changed: 0xdca561,
        invalid: 0xe82424,
        italic_comments: true,
        italic_keywords: false,
    },
    Palette {
        name: "Catppuccin Mocha",
        light: false,
        bg: 0x1e1e2e,
        fg: 0xcdd6f4,
        caret: 0xf5e0dc,
        selection: 0x3e4058,
        line_hl: 0x272738,
        gutter: 0x585b70,
        gutter_active: 0xb4befe,
        comment: 0x9399b2,
        keyword: 0xcba6f7,
        operator: 0x89dceb,
        punctuation: 0x9399b2,
        string: 0xa6e3a1,
        escape: 0xf5c2e7,
        number: 0xfab387,
        constant: 0xfab387,
        function: 0x89b4fa,
        func_call: 0x89b4fa,
        ty: 0xf9e2af,
        parameter: 0xeba0ac,
        property: 0xb4befe,
        tag: 0x89b4fa,
        attribute: 0xf9e2af,
        macro_: 0x94e2d5,
        heading: 0xf38ba8,
        link: 0x74c7ec,
        inserted: 0xa6e3a1,
        deleted: 0xf38ba8,
        changed: 0xf9e2af,
        invalid: 0xf38ba8,
        italic_comments: true,
        italic_keywords: false,
    },
    Palette {
        name: "Rosé Pine",
        light: false,
        bg: 0x191724,
        fg: 0xe0def4,
        caret: 0xe0def4,
        selection: 0x403d52,
        line_hl: 0x21202e,
        gutter: 0x6e6a86,
        gutter_active: 0xe0def4,
        comment: 0x6e6a86,
        keyword: 0x31748f,
        operator: 0x908caa,
        punctuation: 0x908caa,
        string: 0xf6c177,
        escape: 0x31748f,
        number: 0xf6c177,
        constant: 0xebbcba,
        function: 0xebbcba,
        func_call: 0xebbcba,
        ty: 0x9ccfd8,
        parameter: 0xc4a7e7,
        property: 0x9ccfd8,
        tag: 0x9ccfd8,
        attribute: 0xc4a7e7,
        macro_: 0xc4a7e7,
        heading: 0xc4a7e7,
        link: 0x9ccfd8,
        inserted: 0x9ccfd8,
        deleted: 0xeb6f92,
        changed: 0xf6c177,
        invalid: 0xeb6f92,
        italic_comments: true,
        italic_keywords: false,
    },
    Palette {
        name: "Everforest Dark",
        light: false,
        bg: 0x2d353b,
        fg: 0xd3c6aa,
        caret: 0xd3c6aa,
        selection: 0x543a48,
        line_hl: 0x343f44,
        gutter: 0x7a8478,
        gutter_active: 0x9da9a0,
        comment: 0x859289,
        keyword: 0xe67e80,
        operator: 0xe69875,
        punctuation: 0x9da9a0,
        string: 0xa7c080,
        escape: 0xdbbc7f,
        number: 0xd699b6,
        constant: 0xd699b6,
        function: 0xa7c080,
        func_call: 0xa7c080,
        ty: 0xdbbc7f,
        parameter: 0xd3c6aa,
        property: 0x7fbbb3,
        tag: 0xe69875,
        attribute: 0xd699b6,
        macro_: 0x83c092,
        heading: 0xe69875,
        link: 0x7fbbb3,
        inserted: 0xa7c080,
        deleted: 0xe67e80,
        changed: 0x7fbbb3,
        invalid: 0xe67e80,
        italic_comments: true,
        italic_keywords: false,
    },
    Palette {
        name: "Dracula",
        light: false,
        bg: 0x282a36,
        fg: 0xf8f8f2,
        caret: 0xf8f8f2,
        selection: 0x44475a,
        line_hl: 0x313341,
        gutter: 0x6272a4,
        gutter_active: 0xf8f8f2,
        comment: 0x6272a4,
        keyword: 0xff79c6,
        operator: 0xff79c6,
        punctuation: 0xf8f8f2,
        string: 0xf1fa8c,
        escape: 0xff79c6,
        number: 0xbd93f9,
        constant: 0xbd93f9,
        function: 0x50fa7b,
        func_call: 0x50fa7b,
        ty: 0x8be9fd,
        parameter: 0xffb86c,
        property: 0xf8f8f2,
        tag: 0xff79c6,
        attribute: 0x50fa7b,
        macro_: 0x8be9fd,
        heading: 0xbd93f9,
        link: 0x8be9fd,
        inserted: 0x50fa7b,
        deleted: 0xff5555,
        changed: 0xffb86c,
        invalid: 0xff5555,
        italic_comments: false,
        italic_keywords: false,
    },
    Palette {
        name: "Solarized Dark",
        light: false,
        bg: 0x002b36,
        fg: 0x839496,
        caret: 0x93a1a1,
        selection: 0x0e4757,
        line_hl: 0x073642,
        gutter: 0x586e75,
        gutter_active: 0x93a1a1,
        comment: 0x586e75,
        keyword: 0x859900,
        operator: 0x859900,
        punctuation: 0x657b83,
        string: 0x2aa198,
        escape: 0xdc322f,
        number: 0xd33682,
        constant: 0x6c71c4,
        function: 0x268bd2,
        func_call: 0x268bd2,
        ty: 0xb58900,
        parameter: 0x839496,
        property: 0x93a1a1,
        tag: 0x268bd2,
        attribute: 0x93a1a1,
        macro_: 0xcb4b16,
        heading: 0x268bd2,
        link: 0x6c71c4,
        inserted: 0x859900,
        deleted: 0xdc322f,
        changed: 0xb58900,
        invalid: 0xdc322f,
        italic_comments: true,
        italic_keywords: false,
    },
    Palette {
        name: "Solarized Light",
        light: true,
        bg: 0xfdf6e3,
        fg: 0x657b83,
        caret: 0x586e75,
        selection: 0xe4dcc4,
        line_hl: 0xeee8d5,
        gutter: 0x93a1a1,
        gutter_active: 0x586e75,
        comment: 0x93a1a1,
        keyword: 0x859900,
        operator: 0x859900,
        punctuation: 0x839496,
        string: 0x2aa198,
        escape: 0xdc322f,
        number: 0xd33682,
        constant: 0x6c71c4,
        function: 0x268bd2,
        func_call: 0x268bd2,
        ty: 0xb58900,
        parameter: 0x657b83,
        property: 0x586e75,
        tag: 0x268bd2,
        attribute: 0x93a1a1,
        macro_: 0xcb4b16,
        heading: 0x268bd2,
        link: 0x6c71c4,
        inserted: 0x859900,
        deleted: 0xdc322f,
        changed: 0xb58900,
        invalid: 0xdc322f,
        italic_comments: true,
        italic_keywords: false,
    },
    Palette {
        name: "Nord",
        light: false,
        bg: 0x2e3440,
        fg: 0xd8dee9,
        caret: 0xd8dee9,
        selection: 0x434c5e,
        line_hl: 0x3b4252,
        gutter: 0x4c566a,
        gutter_active: 0xd8dee9,
        comment: 0x616e88,
        keyword: 0x81a1c1,
        operator: 0x81a1c1,
        punctuation: 0xeceff4,
        string: 0xa3be8c,
        escape: 0xebcb8b,
        number: 0xb48ead,
        constant: 0x81a1c1,
        function: 0x88c0d0,
        func_call: 0x88c0d0,
        ty: 0x8fbcbb,
        parameter: 0xd8dee9,
        property: 0xd8dee9,
        tag: 0x81a1c1,
        attribute: 0x8fbcbb,
        macro_: 0x5e81ac,
        heading: 0x88c0d0,
        link: 0x88c0d0,
        inserted: 0xa3be8c,
        deleted: 0xbf616a,
        changed: 0xebcb8b,
        invalid: 0xbf616a,
        italic_comments: false,
        italic_keywords: false,
    },
    Palette {
        name: "Tokyo Night",
        light: false,
        bg: 0x1a1b26,
        fg: 0xa9b1d6,
        caret: 0xc0caf5,
        selection: 0x283457,
        line_hl: 0x1f2335,
        gutter: 0x3b4261,
        gutter_active: 0x737aa2,
        comment: 0x565f89,
        keyword: 0xbb9af7,
        operator: 0x89ddff,
        punctuation: 0x89ddff,
        string: 0x9ece6a,
        escape: 0x89ddff,
        number: 0xff9e64,
        constant: 0xff9e64,
        function: 0x7aa2f7,
        func_call: 0x7aa2f7,
        ty: 0x2ac3de,
        parameter: 0xe0af68,
        property: 0x73daca,
        tag: 0xf7768e,
        attribute: 0xbb9af7,
        macro_: 0x7dcfff,
        heading: 0x7aa2f7,
        link: 0x73daca,
        inserted: 0x449dab,
        deleted: 0x914c54,
        changed: 0x6183bb,
        invalid: 0xdb4b4b,
        italic_comments: true,
        italic_keywords: true,
    },
    Palette {
        name: "GitHub Dark",
        light: false,
        bg: 0x0d1117,
        fg: 0xe6edf3,
        caret: 0x2f81f7,
        selection: 0x264f78,
        line_hl: 0x161b22,
        gutter: 0x6e7681,
        gutter_active: 0xe6edf3,
        comment: 0x8b949e,
        keyword: 0xff7b72,
        operator: 0xff7b72,
        punctuation: 0xe6edf3,
        string: 0xa5d6ff,
        escape: 0x79c0ff,
        number: 0x79c0ff,
        constant: 0x79c0ff,
        function: 0xd2a8ff,
        func_call: 0xd2a8ff,
        ty: 0xffa657,
        parameter: 0xe6edf3,
        property: 0x79c0ff,
        tag: 0x7ee787,
        attribute: 0x79c0ff,
        macro_: 0xd2a8ff,
        heading: 0x1f6feb,
        link: 0xa5d6ff,
        inserted: 0x3fb950,
        deleted: 0xf85149,
        changed: 0xd29922,
        invalid: 0xf85149,
        italic_comments: false,
        italic_keywords: false,
    },
    Palette {
        name: "GitHub Light",
        light: true,
        bg: 0xffffff,
        fg: 0x1f2328,
        caret: 0x0969da,
        selection: 0xcce2fa,
        line_hl: 0xf6f8fa,
        gutter: 0x8c959f,
        gutter_active: 0x1f2328,
        comment: 0x6e7781,
        keyword: 0xcf222e,
        operator: 0xcf222e,
        punctuation: 0x1f2328,
        string: 0x0a3069,
        escape: 0x0550ae,
        number: 0x0550ae,
        constant: 0x0550ae,
        function: 0x8250df,
        func_call: 0x8250df,
        ty: 0x953800,
        parameter: 0x1f2328,
        property: 0x0550ae,
        tag: 0x116329,
        attribute: 0x0550ae,
        macro_: 0x8250df,
        heading: 0x0550ae,
        link: 0x0a3069,
        inserted: 0x116329,
        deleted: 0x82071e,
        changed: 0x953800,
        invalid: 0xcf222e,
        italic_comments: false,
        italic_keywords: false,
    },
    Palette {
        name: "Xcode Dark",
        light: false,
        bg: 0x1f1f24,
        fg: 0xdfdfe0,
        caret: 0xffffff,
        selection: 0x515b70,
        line_hl: 0x23252b,
        gutter: 0x747478,
        gutter_active: 0xdfdfe0,
        comment: 0x6c7986,
        keyword: 0xfc5fa3,
        operator: 0xdfdfe0,
        punctuation: 0xdfdfe0,
        string: 0xfc6a5d,
        escape: 0xfc6a5d,
        number: 0xd0bf69,
        constant: 0xd0bf69,
        function: 0x41a1c0,
        func_call: 0xa167e6,
        ty: 0x5dd8ff,
        parameter: 0xdfdfe0,
        property: 0xa167e6,
        tag: 0xfc5fa3,
        attribute: 0xbf8555,
        macro_: 0xfd8f3f,
        heading: 0x5dd8ff,
        link: 0x5482ff,
        inserted: 0x67b7a4,
        deleted: 0xfc6a5d,
        changed: 0xd0bf69,
        invalid: 0xfc6a5d,
        italic_comments: false,
        italic_keywords: false,
    },
];

/// Editor chrome colors derived from the syntax theme.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EditorColors {
    pub bg: Color32,
    pub fg: Color32,
    pub caret: Color32,
    pub selection: Color32,
    pub line_hl: Color32,
    pub gutter: Color32,
    pub gutter_active: Color32,
    /// Background of find matches.
    pub find: Color32,
    /// Outline of the current find match.
    pub find_current: Color32,
    pub light: bool,
}

/// A ready-to-use syntax theme.
pub struct SyntaxTheme {
    pub name: &'static str,
    pub theme: Theme,
    pub colors: EditorColors,
}

fn blend(a: u32, b: u32, t: f32) -> Color32 {
    let (a, b) = (c32(a), c32(b));
    let mix = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(mix(a.r(), b.r()), mix(a.g(), b.g()), mix(a.b(), b.b()))
}

fn item(scope: &str, fg: u32, style: Option<FontStyle>) -> Option<ThemeItem> {
    let scope = ScopeSelectors::from_str(scope).ok()?;
    Some(ThemeItem {
        scope,
        style: StyleModifier { foreground: Some(rgb(fg)), background: None, font_style: style },
    })
}

fn build(p: &Palette) -> SyntaxTheme {
    let italic = Some(FontStyle::ITALIC);
    let plain = Some(FontStyle::empty());
    let cmt = if p.italic_comments { italic } else { plain };
    let kw = if p.italic_keywords { italic } else { plain };
    let rules: Vec<(&str, u32, Option<FontStyle>)> = vec![
        ("comment, punctuation.definition.comment", p.comment, cmt),
        ("string, punctuation.definition.string, markup.raw, markup.inline.raw", p.string, None),
        ("constant.character.escape, string.regexp, constant.character", p.escape, None),
        ("constant.numeric", p.number, None),
        ("constant.language, constant.other, support.constant, variable.other.constant, variable.other.enummember", p.constant, None),
        ("keyword, storage, storage.type, storage.modifier, keyword.control, variable.language", p.keyword, kw),
        ("keyword.operator, punctuation.accessor, punctuation.separator.namespace", p.operator, plain),
        ("punctuation, meta.brace, punctuation.separator, punctuation.terminator, punctuation.section", p.punctuation, None),
        ("entity.name.function, meta.function entity.name, support.function.builtin", p.function, None),
        ("variable.function, support.function, meta.function-call entity.name.function, meta.function-call.generic", p.func_call, None),
        ("entity.name.type, entity.name.class, entity.name.struct, entity.name.enum, entity.name.trait, entity.name.interface, entity.name.union, entity.name.impl, support.type, support.class, entity.other.inherited-class, storage.type.primitive, storage.type.numeric, entity.name.namespace, entity.name.module", p.ty, None),
        ("variable.parameter, meta.parameter", p.parameter, None),
        ("variable.other.member, variable.other.property, support.variable.property, meta.object-literal.key, entity.name.tag.yaml, meta.mapping.key string, support.type.property-name, entity.name.label", p.property, None),
        ("entity.name.tag, meta.tag punctuation.definition.tag", p.tag, None),
        ("entity.other.attribute-name, meta.annotation, meta.attribute, entity.name.function.decorator, punctuation.definition.annotation", p.attribute, None),
        ("support.macro, entity.name.macro, meta.preprocessor, keyword.other.preprocessor, entity.name.function.preprocessor, variable.function.macro", p.macro_, None),
        ("markup.heading, markup.heading entity.name, punctuation.definition.heading", p.heading, None),
        ("markup.bold", p.fg, Some(FontStyle::BOLD)),
        ("markup.italic", p.fg, italic),
        ("markup.underline.link, markup.link, string.other.link, meta.link", p.link, Some(FontStyle::UNDERLINE)),
        ("markup.quote", p.comment, italic),
        ("markup.list punctuation.definition.list_item, punctuation.definition.list.begin", p.keyword, None),
        ("markup.inserted, meta.diff.header.to-file, punctuation.definition.inserted", p.inserted, None),
        ("markup.deleted, meta.diff.header.from-file, punctuation.definition.deleted", p.deleted, None),
        ("markup.changed, meta.diff.range, meta.diff.header", p.changed, None),
        ("invalid, invalid.illegal", p.invalid, None),
    ];
    let scopes = rules.into_iter().filter_map(|(s, c, f)| item(s, c, f)).collect();
    let settings = ThemeSettings {
        foreground: Some(rgb(p.fg)),
        background: Some(rgb(p.bg)),
        caret: Some(rgb(p.caret)),
        line_highlight: Some(rgb(p.line_hl)),
        selection: Some(rgb(p.selection)),
        gutter: Some(rgb(p.bg)),
        gutter_foreground: Some(rgb(p.gutter)),
        ..ThemeSettings::default()
    };
    let colors = EditorColors {
        bg: c32(p.bg),
        fg: c32(p.fg),
        caret: c32(p.caret),
        selection: c32(p.selection),
        line_hl: c32(p.line_hl),
        gutter: c32(p.gutter),
        gutter_active: c32(p.gutter_active),
        find: blend(p.bg, p.fg, if p.light { 0.16 } else { 0.22 }),
        find_current: c32(p.fg),
        light: p.light,
    };
    SyntaxTheme {
        name: p.name,
        theme: Theme { name: Some(p.name.into()), author: None, settings, scopes },
        colors,
    }
}

fn all() -> &'static [Arc<SyntaxTheme>] {
    static THEMES: OnceLock<Vec<Arc<SyntaxTheme>>> = OnceLock::new();
    THEMES.get_or_init(|| PALETTES.iter().map(|p| Arc::new(build(p))).collect())
}

/// Theme names in menu order; the first is the default.
pub fn names() -> Vec<String> {
    PALETTES.iter().map(|p| p.name.to_string()).collect()
}

/// Theme by name (case-insensitive), falling back to the default.
pub fn get(name: &str) -> Arc<SyntaxTheme> {
    let themes = all();
    themes
        .iter()
        .find(|t| t.name.eq_ignore_ascii_case(name))
        .unwrap_or(&themes[0])
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_list() {
        let n = names();
        assert_eq!(n[0], "OLED");
        for want in [
            "Kanagawa",
            "Catppuccin Mocha",
            "Rosé Pine",
            "Everforest Dark",
            "Dracula",
            "Solarized Dark",
            "Solarized Light",
            "Nord",
            "Tokyo Night",
            "GitHub Dark",
            "GitHub Light",
            "Xcode Dark",
        ] {
            assert!(n.iter().any(|x| x == want), "missing {want}");
        }
        let mut dedup = n.clone();
        dedup.dedup();
        assert_eq!(dedup.len(), n.len());
    }

    #[test]
    fn themes_build_with_all_rules() {
        for name in names() {
            let t = get(&name);
            assert_eq!(t.name, name);
            // Every scope selector parsed.
            assert_eq!(t.theme.scopes.len(), 26, "{name}");
            assert!(t.theme.settings.background.is_some());
        }
        assert_eq!(get("oled").name, "OLED");
        assert_eq!(get("does not exist").name, "OLED");
        assert_eq!(get("OLED").colors.bg, Color32::BLACK);
        assert!(get("GitHub Light").colors.light);
    }

    #[test]
    fn highlighting_uses_theme_colors() {
        use syntect::easy::HighlightLines;
        let ss = syntect::parsing::SyntaxSet::load_defaults_newlines();
        let syntax = ss.find_syntax_by_extension("rs").unwrap();
        let theme = get("Dracula");
        let mut h = HighlightLines::new(syntax, &theme.theme);
        let spans = h.highlight_line("fn main() { let s = \"x\"; } // c\n", &ss).unwrap();
        let color_of = |needle: &str| {
            spans.iter().find(|(_, t)| t.trim() == needle).map(|(s, _)| (s.foreground.r, s.foreground.g, s.foreground.b))
        };
        assert_eq!(color_of("fn"), Some((0xff, 0x79, 0xc6)));
        assert_eq!(color_of("x"), Some((0xf1, 0xfa, 0x8c)));
        assert_eq!(color_of("//"), Some((0x62, 0x72, 0xa4)));
    }
}
