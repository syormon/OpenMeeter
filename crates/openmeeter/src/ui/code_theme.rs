//! The script editor's colours: VS Code's "Dark Modern", built as a syntect theme
//! for egui_extras' highlighter (none of the themes it bundles is close).

use std::str::FromStr;
use std::sync::LazyLock;

use eframe::egui::{self, Color32};
use egui_extras::syntax_highlighting::{self, CodeTheme, SyntectSettings};
use syntect::highlighting::{Color, ScopeSelectors, StyleModifier, Theme, ThemeItem, ThemeSettings};

/// Dark Modern's editor background.
pub const BACKGROUND: Color32 = Color32::from_rgb(0x1f, 0x1f, 0x1f);

const FOREGROUND: u32 = 0xcccccc;
const SELECTION: u32 = 0x264f78;

/// Token colours, from VS Code's Dark+ (which Dark Modern uses for code):
/// (scopes, colour). Later rules win over earlier ones for the same scope.
const RULES: &[(&str, u32)] = &[
    ("comment, punctuation.definition.comment", 0x6a9955),
    ("string, punctuation.definition.string", 0xce9178),
    ("constant.character.escape", 0xd7ba7d),
    ("constant.numeric", 0xb5cea8),
    ("constant.language", 0x569cd6),
    ("keyword, storage.type, storage.modifier", 0x569cd6),
    ("keyword.control, keyword.other.import", 0xc586c0),
    ("keyword.operator", 0xd4d4d4),
    ("keyword.operator.logical, keyword.operator.word", 0x569cd6),
    ("variable, variable.parameter, meta.definition.variable", 0x9cdcfe),
    ("variable.language", 0x569cd6),
    ("entity.name.function, support.function, meta.function-call", 0xdcdcaa),
    ("support.class, entity.name.type, entity.name.class", 0x4ec9b0),
    ("support.constant, variable.other.constant", 0x4fc1ff),
    ("punctuation", 0xcccccc),
];

fn color(rgb: u32) -> Color {
    let [_, r, g, b] = rgb.to_be_bytes();
    Color { r, g, b, a: 0xff }
}

fn dark_modern() -> Theme {
    let scopes = RULES.iter().map(|(scope, rgb)| ThemeItem {
        scope: ScopeSelectors::from_str(scope).expect("valid scope selector"),
        // No italics: egui_extras draws italic text underlined.
        style: StyleModifier { foreground: Some(color(*rgb)), background: None, font_style: None },
    });
    Theme {
        name: Some("Dark Modern".into()),
        author: None,
        settings: ThemeSettings {
            foreground: Some(color(FOREGROUND)),
            background: Some(color(0x1f1f1f)),
            caret: Some(color(0xaeafad)),
            selection: Some(color(SELECTION)),
            ..Default::default()
        },
        scopes: scopes.collect(),
    }
}

/// egui_extras' grammars, with Dark Modern under every theme name so whichever
/// one the code theme picks (it follows light/dark mode) gets these colours.
static SETTINGS: LazyLock<SyntectSettings> = LazyLock::new(|| {
    let mut settings = SyntectSettings::default();
    let theme = dark_modern();
    for slot in settings.ts.themes.values_mut() {
        *slot = theme.clone();
    }
    settings
});

/// `code` as Lua, in Dark Modern colours.
pub fn highlight_lua(ctx: &egui::Context, style: &egui::Style, code: &str) -> egui::text::LayoutJob {
    // The editor is always dark, so the dark code theme (its font, and the theme
    // name that SETTINGS maps to Dark Modern).
    let theme = CodeTheme::dark(egui::TextStyle::Monospace.resolve(style).size);
    // Memoized by the settings' address, so this is cheap every frame.
    syntax_highlighting::highlight_with(ctx, style, &theme, code, "lua", &SETTINGS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lua_gets_dark_modern_colours() {
        let ctx = egui::Context::default();
        let job = highlight_lua(&ctx, &ctx.global_style(), "-- note\nlocal x = \"hi\" + 12\nif x then print(x) end\n");
        let colour_of = |word: &str| {
            let at = job.text.find(word).expect("in the text");
            job.sections.iter().find(|s| s.byte_range.contains(&egui::text::ByteIndex(at))).map(|s| s.format.color).expect("a section")
        };
        assert_eq!(colour_of("note"), Color32::from_rgb(0x6a, 0x99, 0x55), "comment green");
        assert_eq!(colour_of("hi"), Color32::from_rgb(0xce, 0x91, 0x78), "string orange");
        assert_eq!(colour_of("12"), Color32::from_rgb(0xb5, 0xce, 0xa8), "number pale green");
        assert_eq!(colour_of("if"), Color32::from_rgb(0xc5, 0x86, 0xc0), "control keyword purple");
    }
}
