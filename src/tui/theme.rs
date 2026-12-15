//! The full-screen view's colours, as named roles (text, dim, accent, warning,
//! ...) filled from a theme. The themes are GPUI Kit's, bundled from
//! `themes/` (see NOTICE), and the user's own in the same format in the
//! `themes` folder of Arko's folder. `terminal` keeps the terminal's own
//! colours instead.
//!
//! A theme paints the whole screen, its background too, so the view looks
//! the same whatever the console's palette is (Windows PowerShell's blue
//! one included). That takes more than the 16 colours. With 24-bit colour
//! the theme's own, with 256 the nearest of xterm's, and with fewer the
//! `terminal` theme. The console's palette itself is never changed, because leaving
//! the alternate screen brings its colours back.
//!
//! The terminal's own background is set to the theme's while the view runs
//! ([`Theme::terminal_background`]), so the margin many terminals keep
//! around the cells takes it too. That's only where the terminal said its
//! own at start, and the view puts it back when it ends, also after a panic
//! or a signal.

use std::collections::HashMap;
use std::path::Path;

use termelon::caps::ColorDepth;
use termelon::style::{Color, Modifier, Style};
use termelon::widgets::BorderSet;

use crate::glyphs::{self, Symbols};

/// The theme Arko starts with when none is chosen.
pub const DEFAULT: &str = "macOS Classic Dark";
/// The theme of the terminal's own colours and background.
pub const TERMINAL: &str = "terminal";
/// The setting that chooses the theme, a variant's name, or `terminal`.
pub const SETTING: &str = crate::credentials::THEME;

include!("themes.rs");

/// A colour as red, green, and blue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    /// `#RRGGBB`, or `#RRGGBBAA` blended onto `under`.
    fn parse(text: &str, under: Option<Rgb>) -> Option<Rgb> {
        let hex = text.trim().strip_prefix('#')?;
        let byte = |at: usize| u8::from_str_radix(hex.get(at..at + 2)?, 16).ok();
        let color = Rgb(byte(0)?, byte(2)?, byte(4)?);
        match hex.len() {
            6 => Some(color),
            8 => {
                let alpha = byte(6)? as f64 / 255.0;
                Some(match under {
                    Some(under) => under.mix(color, alpha),
                    None => color,
                })
            }
            _ => None,
        }
    }

    /// This colour moved `amount` (0 to 1) of the way to `other`.
    fn mix(self, other: Rgb, amount: f64) -> Rgb {
        let channel = |a: u8, b: u8| (a as f64 + (b as f64 - a as f64) * amount).round() as u8;
        Rgb(
            channel(self.0, other.0),
            channel(self.1, other.1),
            channel(self.2, other.2),
        )
    }

    /// WCAG's relative luminance.
    fn luminance(self) -> f64 {
        let linear = |c: u8| {
            let c = c as f64 / 255.0;
            if c <= 0.03928 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(self.0) + 0.7152 * linear(self.1) + 0.0722 * linear(self.2)
    }

    /// WCAG's contrast ratio of two colours, from 1 to 21.
    pub fn contrast(self, other: Rgb) -> f64 {
        let (a, b) = (self.luminance(), other.luminance());
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    /// The xterm-256 colour nearest this one (of the colour cube and the
    /// grays, as the first 16 follow the terminal's palette).
    pub fn xterm256(self) -> u8 {
        const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
        let distance = |other: Rgb| {
            let d = |a: u8, b: u8| (a as i32 - b as i32).pow(2);
            d(self.0, other.0) + d(self.1, other.1) + d(self.2, other.2)
        };
        let nearest_level = |c: u8| {
            (0..6)
                .min_by_key(|&i| (LEVELS[i] as i32 - c as i32).abs())
                .unwrap_or(0)
        };
        let (r, g, b) = (
            nearest_level(self.0),
            nearest_level(self.1),
            nearest_level(self.2),
        );
        let cube = (16 + 36 * r + 6 * g + b) as u8;
        let cube_color = Rgb(LEVELS[r], LEVELS[g], LEVELS[b]);
        let gray = (0..24u8)
            .min_by_key(|&i| distance(Rgb(8 + 10 * i, 8 + 10 * i, 8 + 10 * i)))
            .unwrap_or(0);
        let gray_color = Rgb(8 + 10 * gray, 8 + 10 * gray, 8 + 10 * gray);
        if distance(gray_color) < distance(cube_color) {
            232 + gray
        } else {
            cube
        }
    }
}

/// `color` as red, green, and blue, where it says them, as a 24-bit colour, or
/// one of xterm's 256 past the first 16 (which follow the terminal's
/// palette).
fn rgb(color: Color) -> Option<Rgb> {
    const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
    match color {
        Color::Rgb(r, g, b) => Some(Rgb(r, g, b)),
        Color::Indexed(index @ 16..=231) => {
            let cube = index - 16;
            Some(Rgb(
                LEVELS[usize::from(cube / 36)],
                LEVELS[usize::from(cube / 6 % 6)],
                LEVELS[usize::from(cube % 6)],
            ))
        }
        Color::Indexed(index @ 232..=255) => {
            let gray = 8 + 10 * (index - 232);
            Some(Rgb(gray, gray, gray))
        }
        _ => None,
    }
}

/// How many colours the terminal shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Depth {
    /// 24-bit colour.
    Rgb,
    /// xterm's 256.
    Ansi256,
    /// The 16 of the terminal's palette, though themes need more.
    Ansi16,
}

/// The colours a terminal that shows `colors` gets, as the terminal said
/// when it was opened. NO_COLOR asks for none, so the terminal's colours
/// are kept.
pub fn depth(colors: ColorDepth) -> Depth {
    if !std::env::var("NO_COLOR").unwrap_or_default().is_empty() {
        return Depth::Ansi16;
    }
    match colors {
        ColorDepth::TrueColor => Depth::Rgb,
        ColorDepth::Ansi256 => Depth::Ansi256,
        _ => Depth::Ansi16,
    }
}

/// The corners of bordered elements (overlays, panels, menus).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Corners {
    Square,
    /// Only debug builds choose it, for now.
    #[cfg_attr(not(debug_assertions), allow(dead_code))]
    Rounded,
}

impl Corners {
    /// Square, for every theme for now, since whether rounded corners suit the
    /// terminal is still open. (A theme's `radius` could choose later.)
    /// Debug builds take ARKO_CORNERS=rounded, to compare the two.
    fn chosen() -> Self {
        #[cfg(debug_assertions)]
        if std::env::var("ARKO_CORNERS").is_ok_and(|value| value == "rounded") {
            return Corners::Rounded;
        }
        Corners::Square
    }
}

/// A theme's light or dark variant, as its file has it.
#[derive(Debug, Clone)]
pub struct Variant {
    pub name: String,
    /// Its corners' radius (6 when the file doesn't say). Not used yet.
    /// See [`Corners`].
    #[allow(dead_code)]
    pub radius: f64,
    /// Its colours by key (`background`, `muted.foreground`, ...).
    colors: HashMap<String, String>,
    /// Its code's styles by highlight name (`keyword`, `string.escape`),
    /// as its `highlight.syntax` has them.
    syntax: HashMap<String, SyntaxStyle>,
}

/// A theme's style of a highlight name, as its file has it.
#[derive(Debug, Clone, PartialEq)]
struct SyntaxStyle {
    color: Option<String>,
    italic: bool,
    bold: bool,
}

/// A theme file's variants.
#[derive(Debug, Clone)]
pub struct Family {
    pub name: String,
    pub variants: Vec<Variant>,
}

/// The themes there are, the bundled ones and the user's, and what was
/// wrong with the user's files.
#[derive(Debug, Clone, Default)]
pub struct Catalog {
    pub families: Vec<Family>,
    pub warnings: Vec<String>,
}

#[derive(serde::Deserialize)]
struct File {
    name: String,
    themes: Vec<FileVariant>,
}

#[derive(serde::Deserialize)]
struct FileVariant {
    name: String,
    #[serde(default)]
    colors: HashMap<String, serde_json::Value>,
    #[serde(default)]
    highlight: serde_json::Value,
    radius: Option<f64>,
}

/// The variants of a theme file's `text`, or an error when it isn't one.
fn family(text: &str) -> Result<Family, String> {
    let file: File = serde_json::from_str(text).map_err(|error| error.to_string())?;
    let mut variants = Vec::new();
    for variant in file.themes {
        let colors: HashMap<String, String> = variant
            .colors
            .into_iter()
            .filter_map(|(key, value)| Some((key, value.as_str()?.to_string())))
            .collect();
        for key in ["background", "foreground"] {
            if colors
                .get(key)
                .and_then(|value| Rgb::parse(value, None))
                .is_none()
            {
                return Err(format!("{} has no {key} colour", variant.name));
            }
        }
        let syntax = variant.highlight["syntax"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(name, style)| {
                let style = SyntaxStyle {
                    color: style["color"].as_str().map(str::to_string),
                    italic: matches!(style["font_style"].as_str(), Some("italic" | "oblique")),
                    bold: style["font_weight"]
                        .as_f64()
                        .is_some_and(|weight| weight >= 600.0),
                };
                (name.clone(), style)
            })
            .collect();
        variants.push(Variant {
            name: variant.name,
            radius: variant.radius.unwrap_or(6.0),
            colors,
            syntax,
        });
    }
    if variants.is_empty() {
        return Err("it has no themes".into());
    }
    Ok(Family {
        name: file.name,
        variants,
    })
}

impl Catalog {
    /// The bundled themes, then those in `folder` (`*.json`). A theme
    /// there with a bundled one's name takes its place.
    pub fn load(folder: Option<&Path>) -> Self {
        let mut catalog = Catalog::default();
        for (file, text) in BUNDLED {
            match family(text) {
                Ok(family) => catalog.families.push(family),
                Err(error) => catalog
                    .warnings
                    .push(format!("the bundled theme {file} is broken ({error})")),
            }
        }
        let Some(folder) = folder else {
            return catalog;
        };
        let Ok(entries) = std::fs::read_dir(folder) else {
            return catalog;
        };
        let mut paths: Vec<_> = entries
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
            .collect();
        paths.sort();
        for path in paths {
            let read = std::fs::read_to_string(&path).map_err(|error| error.to_string());
            match read.and_then(|text| family(&text)) {
                Ok(family) => {
                    let names: Vec<String> = family
                        .variants
                        .iter()
                        .map(|variant| variant.name.to_lowercase())
                        .collect();
                    for other in &mut catalog.families {
                        other
                            .variants
                            .retain(|variant| !names.contains(&variant.name.to_lowercase()));
                    }
                    catalog
                        .families
                        .retain(|family| !family.variants.is_empty());
                    catalog.families.push(family);
                }
                Err(error) => catalog.warnings.push(format!(
                    "The theme file {} was left out ({error}).",
                    path.display()
                )),
            }
        }
        catalog
    }

    /// The variant named `name`, in any case.
    pub fn find(&self, name: &str) -> Option<&Variant> {
        let name = name.trim();
        self.families
            .iter()
            .flat_map(|family| &family.variants)
            .find(|variant| variant.name.eq_ignore_ascii_case(name))
    }

    /// Selects `name` (including `terminal`) for a terminal of color depth
    /// `depth`. Falls back to the default for unknown names and to
    /// `terminal` when too few colors are available.
    pub fn theme(&self, name: &str, depth: Depth) -> Theme {
        if depth == Depth::Ansi16 || name.trim().eq_ignore_ascii_case(TERMINAL) {
            return Theme::terminal();
        }
        match self.find(name).or_else(|| self.find(DEFAULT)) {
            Some(variant) => Theme::of(variant, depth),
            None => Theme::terminal(),
        }
    }

    /// Every theme's name in the order the picker lists them, by family,
    /// with `terminal` last.
    pub fn names(&self) -> Vec<(String, String)> {
        let mut names: Vec<(String, String)> = self
            .families
            .iter()
            .flat_map(|family| {
                family
                    .variants
                    .iter()
                    .map(|variant| (family.name.clone(), variant.name.clone()))
            })
            .collect();
        names.push(("Terminal".into(), TERMINAL.into()));
        names
    }
}

/// The view's colours, by role.
#[derive(Debug, Clone, PartialEq)]
pub struct Theme {
    /// The variant's name, or `terminal`.
    pub name: String,
    /// The whole screen's. `Reset` keeps the terminal's.
    pub background: Color,
    pub text: Color,
    /// Text that matters less, such as tool activity, notices, the status line.
    pub dim: Color,
    /// The one accent, as text or lines on the background, such as the user's
    /// margin bar, the prompt, links, what is selected.
    pub accent: Color,
    /// The accent as a filled background (a menu's selected row), and the
    /// text on it.
    pub fill: Color,
    pub on_fill: Color,
    /// A surface a little apart from the background, such as the input box, code,
    /// keys.
    pub surface: Color,
    /// Overlays and menus.
    pub raised: Color,
    pub border: Color,
    /// A selected message's background.
    pub selection: Color,
    /// The user's messages' background, a quiet band, a little apart from
    /// the background, so they stand out from the agent's work.
    pub user: Color,
    pub warning: Color,
    pub error: Color,
    pub success: Color,
    /// The corners of bordered elements.
    pub corners: Corners,
    /// Dim text is the terminal's faint style, not a colour.
    faint: bool,
    /// The style of each highlight name of code (by its place in
    /// `HIGHLIGHT_NAMES`), the theme's own, else its first word's
    /// (`string.escape` takes `string`'s). A name with neither shows in the
    /// text's colour, and the `terminal` theme has none at all.
    syntax: Vec<Option<(Rgb, Modifier)>>,
    /// A diff's removed and added lines' backgrounds, the error and success
    /// colours faint over the background, which the `terminal` theme hasn't.
    tints: Option<(Rgb, Rgb)>,
    /// The colours the terminal shows, which a colour is painted for.
    depth: Depth,
}

/// A diff's line that a tint marks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tint {
    Removed,
    Added,
}

/// `color`, darker on a light `on` (lighter on a dark one) until it reads
/// there. Its hue stays, so red still says red.
fn readable(color: Rgb, on: Rgb) -> Rgb {
    readable_as(color, on, |color| color)
}

/// [`readable`], where the pair that has to read is the two colours as
/// `shown` turns them into what the terminal shows.
fn readable_as(color: Rgb, on: Rgb, shown: impl Fn(Rgb) -> Rgb) -> Rgb {
    let under = shown(on);
    let toward = if under.luminance() > 0.18 {
        Rgb(0, 0, 0)
    } else {
        Rgb(255, 255, 255)
    };
    let mut shade = color;
    let mut step = 0.0;
    while shown(shade).contrast(under) < READABLE && step < 1.0 {
        step += 0.05;
        shade = color.mix(toward, step);
    }
    shade
}

impl Theme {
    /// The terminal's own colours, its 16, and its background.
    pub fn terminal() -> Self {
        // The classic Windows console doesn't draw faint text.
        let faint = !(cfg!(windows) && crate::glyphs::classic_console());
        Self {
            name: TERMINAL.into(),
            background: Color::Reset,
            text: Color::Reset,
            dim: if faint { Color::Reset } else { Color::DarkGray },
            accent: Color::Cyan,
            fill: Color::Cyan,
            on_fill: Color::Black,
            surface: Color::Reset,
            raised: Color::Reset,
            border: Color::Reset,
            selection: Color::Reset,
            user: Color::Reset,
            warning: Color::Yellow,
            error: Color::Red,
            success: Color::Green,
            corners: Corners::chosen(),
            faint,
            syntax: Vec::new(),
            tints: None,
            depth: Depth::Ansi16,
        }
    }

    /// `variant`'s colours mapped to the roles, each readable on its
    /// background, for a terminal of `depth`.
    pub fn of(variant: &Variant, depth: Depth) -> Self {
        let roles = Roles::of(variant);
        let paint = |color: Rgb| match depth {
            Depth::Rgb => Color::Rgb(color.0, color.1, color.2),
            _ => Color::Indexed(color.xterm256()),
        };
        // The theme's style of each highlight name, its own (a name with a
        // dot may be written with an underscore), else its first word's.
        let syntax = crate::remote::protocol::HIGHLIGHT_NAMES
            .iter()
            .map(|name| {
                let style = [name.to_string(), name.replace('.', "_")]
                    .iter()
                    .find_map(|key| variant.syntax.get(key))
                    .or_else(|| variant.syntax.get(name.split('.').next()?))?;
                let color = Rgb::parse(style.color.as_deref()?, Some(roles.background))?;
                let mut modifier = Modifier::empty();
                if style.italic {
                    modifier |= Modifier::ITALIC;
                }
                if style.bold {
                    modifier |= Modifier::BOLD;
                }
                Some((color, modifier))
            })
            .collect();
        let tints = Some((
            roles.background.mix(roles.error, 0.14),
            roles.background.mix(roles.success, 0.16),
        ));
        Self {
            name: variant.name.clone(),
            background: paint(roles.background),
            text: paint(roles.text),
            dim: paint(roles.dim),
            accent: paint(roles.accent),
            fill: paint(roles.fill),
            on_fill: paint(roles.on_fill),
            surface: paint(roles.surface),
            raised: paint(roles.raised),
            border: paint(roles.border),
            selection: paint(roles.selection),
            user: paint(roles.user),
            warning: paint(roles.warning),
            error: paint(roles.error),
            success: paint(roles.success),
            corners: Corners::chosen(),
            faint: false,
            syntax,
            tints,
            depth,
        }
    }

    /// `color` as this terminal shows it, itself or the nearest of xterm's
    /// 256.
    fn paint(&self, color: Rgb) -> Color {
        match self.depth {
            Depth::Rgb => Color::Rgb(color.0, color.1, color.2),
            _ => Color::Indexed(color.xterm256()),
        }
    }

    /// Whether code shows in the theme's colours, which the `terminal`
    /// theme's doesn't.
    pub fn colours_code(&self) -> bool {
        self.syntax.iter().any(Option::is_some)
    }

    /// The colour of a diff's line that `tint` marks, where the theme has
    /// one.
    fn tint_color(&self, tint: Tint) -> Option<Rgb> {
        let (removed, added) = self.tints?;
        Some(match tint {
            Tint::Removed => removed,
            Tint::Added => added,
        })
    }

    /// The background of a diff's line that `tint` marks, where the theme
    /// has one.
    pub fn tint(&self, tint: Tint) -> Option<Style> {
        Some(Style::new().bg(self.paint(self.tint_color(tint)?)))
    }

    /// `color` on `on` as this terminal shows them, shaded until the two
    /// colours it shows read ([`READABLE`]).
    fn paint_on(&self, color: Rgb, on: Rgb) -> Color {
        self.paint(readable_as(color, on, |color| {
            rgb(self.paint(color)).unwrap_or(color)
        }))
    }

    /// The style of code that its highlighting names `name` (its place in
    /// `HIGHLIGHT_NAMES`), on a diff's line that `tint` marks, where its
    /// colour is shaded until it reads, or `None` for the text's colour.
    pub fn syntax(&self, name: usize, tint: Option<Tint>) -> Option<Style> {
        let (color, modifier) = (*self.syntax.get(name)?)?;
        let color = match tint.and_then(|tint| self.tint_color(tint)) {
            Some(on) => self.paint_on(color, on),
            None => self.paint(color),
        };
        Some(Style::new().fg(color).add_modifier(modifier))
    }

    /// `style` (one of the theme's, as [`text`](Self::text) or
    /// [`error`](Self::error) give it) on a diff's line that `tint` marks,
    /// on the tint, its colour shaded until it reads there. Where the theme
    /// has no tints, `style` as it is.
    pub fn on_tint(&self, style: Style, tint: Tint) -> Style {
        let Some(on) = self.tint_color(tint) else {
            return style;
        };
        let fg = style
            .fg
            .and_then(|fg| rgb(fg).map(|fg| self.paint_on(fg, on)))
            .or(style.fg);
        Style { fg, ..style }.bg(self.paint(on))
    }

    /// Whether this is the terminal's own colours.
    pub fn is_terminal(&self) -> bool {
        self.background == Color::Reset
    }

    /// What the terminal's own background is set to while this theme shows,
    /// the theme's background as the terminal shows it, so the margin a
    /// terminal keeps around its cells matches. `None` for `terminal`, which
    /// keeps the terminal's.
    pub fn terminal_background(&self) -> Option<termelon::caps::Rgb> {
        let Rgb(r, g, b) = rgb(self.background)?;
        Some(termelon::caps::Rgb::new(r, g, b))
    }

    /// The screen, the theme's text on its background.
    pub fn base(&self) -> Style {
        Style::new().fg(self.text).bg(self.background)
    }

    pub fn text(&self) -> Style {
        Style::new().fg(self.text)
    }

    pub fn dim(&self) -> Style {
        if self.faint {
            Style::new().fg(self.dim).add_modifier(Modifier::DIM)
        } else {
            Style::new().fg(self.dim)
        }
    }

    /// Dim text lit `amount` of the way (0 to 1) to the text's colour, for the
    /// highlight that sweeps across what is under way. Where there are no
    /// colours to blend (the terminal's own), it is dim, or past halfway
    /// the text's.
    pub fn lit(&self, amount: f64) -> Style {
        let amount = amount.clamp(0.0, 1.0);
        match (rgb(self.dim), rgb(self.text)) {
            (Some(dim), Some(text)) => {
                let color = dim.mix(text, amount);
                Style::new().fg(match self.dim {
                    Color::Indexed(_) => Color::Indexed(color.xterm256()),
                    _ => Color::Rgb(color.0, color.1, color.2),
                })
            }
            _ if amount >= 0.5 => Style::new().fg(self.text).remove_modifier(Modifier::DIM),
            _ => self.dim(),
        }
    }

    pub fn accent(&self) -> Style {
        Style::new().fg(self.accent)
    }

    pub fn warning(&self) -> Style {
        Style::new().fg(self.warning)
    }

    pub fn error(&self) -> Style {
        Style::new().fg(self.error)
    }

    pub fn success(&self) -> Style {
        Style::new().fg(self.success)
    }

    /// A menu's selected row, or a picker's active choice.
    pub fn chosen(&self) -> Style {
        if self.is_terminal() {
            Style::new().add_modifier(Modifier::REVERSED)
        } else {
            Style::new().fg(self.on_fill).bg(self.fill)
        }
    }

    /// A key, as a keycap, the whole shortcut in one cap (` Ctrl+O `).
    pub fn key(&self) -> Style {
        if self.is_terminal() {
            Style::new().add_modifier(Modifier::REVERSED)
        } else {
            Style::new().fg(self.text).bg(self.surface)
        }
    }

    /// The lines and corners of a bordered element (an overlay, a panel),
    /// rounded or square as the theme's radius says, in the symbols the
    /// terminal shows.
    pub fn borders(&self) -> BorderSet {
        match glyphs::symbols() {
            Symbols::Ascii => BorderSet::ASCII,
            // (The classic console's fonts have no rounded corners.)
            Symbols::Basic => BorderSet::PLAIN,
            Symbols::Full => match self.corners {
                Corners::Square => BorderSet::PLAIN,
                Corners::Rounded => BorderSet::ROUNDED,
            },
        }
    }

    /// Code, in a line of text.
    pub fn code(&self) -> Style {
        if self.is_terminal() {
            Style::new().fg(self.accent)
        } else {
            Style::new().fg(self.text).bg(self.surface)
        }
    }
}

/// A variant's roles, as colours.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Roles {
    background: Rgb,
    text: Rgb,
    dim: Rgb,
    accent: Rgb,
    fill: Rgb,
    on_fill: Rgb,
    surface: Rgb,
    raised: Rgb,
    border: Rgb,
    selection: Rgb,
    user: Rgb,
    warning: Rgb,
    error: Rgb,
    success: Rgb,
}

/// The contrast text needs on its background (WCAG AA).
const READABLE: f64 = 4.5;

impl Roles {
    fn of(variant: &Variant) -> Self {
        let raw = |key: &str| variant.colors.get(key).map(String::as_str);
        let background = raw("background")
            .and_then(|value| Rgb::parse(value, None))
            .unwrap_or(Rgb(0, 0, 0));
        let color = |key: &str| raw(key).and_then(|value| Rgb::parse(value, Some(background)));
        let text = color("foreground").unwrap_or(Rgb(255, 255, 255));
        let first = |keys: &[&str]| keys.iter().find_map(|key| color(key));
        let accent = ["link", "base.blue", "ring", "primary.background"]
            .iter()
            .filter_map(|key| color(key))
            .find(|accent| accent.contrast(background) >= READABLE)
            .unwrap_or_else(|| {
                readable(
                    first(&["link", "base.blue", "ring", "primary.background"]).unwrap_or(text),
                    background,
                )
            });
        let fill = first(&["primary.background"]).unwrap_or(accent);
        let on_fill = match color("primary.foreground") {
            Some(on) if on.contrast(fill) >= READABLE => on,
            _ => {
                let (white, black) = (Rgb(255, 255, 255), Rgb(0, 0, 0));
                if white.contrast(fill) >= black.contrast(fill) {
                    white
                } else {
                    black
                }
            }
        };
        let apart = |color: Rgb| color != background;
        let surface = [
            "list.even.background",
            "secondary.background",
            "muted.background",
        ]
        .iter()
        .filter_map(|key| color(key))
        .find(|surface| apart(*surface))
        .unwrap_or_else(|| background.mix(text, 0.08));
        let raised = first(&["popover.background"])
            .filter(|raised| apart(*raised))
            .unwrap_or(surface);
        let border = first(&["border"])
            .filter(|border| apart(*border))
            .unwrap_or_else(|| background.mix(text, 0.2));
        // The theme's own, else its blue faintly over the background, the
        // first that the text reads on.
        let selection = [
            color("selection.background"),
            color("list.active.background"),
        ]
        .into_iter()
        .flatten()
        .chain([0.25, 0.18, 0.12].map(|amount| background.mix(fill, amount)))
        .chain([surface])
        .find(|selection| apart(*selection) && text.contrast(*selection) >= READABLE)
        .unwrap_or(surface);
        // The theme's muted surface. Every theme sets it a little apart from
        // its background, and never far enough to glare.
        let user = first(&["muted.background"])
            .filter(|user| apart(*user))
            .unwrap_or_else(|| background.mix(text, 0.06));
        Self {
            background,
            text,
            dim: {
                // (Dim text has no hue to keep, so toward the text.)
                let muted = first(&["muted.foreground"]).unwrap_or(background.mix(text, 0.6));
                let mut shade = muted;
                let mut step = 0.0;
                while shade.contrast(background) < READABLE && step < 1.0 {
                    step += 0.1;
                    shade = muted.mix(text, step);
                }
                shade
            },
            accent,
            fill,
            on_fill,
            surface,
            raised,
            border,
            selection,
            user,
            warning: readable(
                first(&["warning.background", "base.yellow"]).unwrap_or(text),
                background,
            ),
            error: readable(first(&["base.red"]).unwrap_or(text), background),
            success: readable(first(&["base.green"]).unwrap_or(text), background),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_parse_with_alpha_blended_onto_the_background() {
        let white = Rgb(255, 255, 255);
        assert_eq!(Rgb::parse("#131313", None), Some(Rgb(0x13, 0x13, 0x13)));
        assert_eq!(
            Rgb::parse("#0060de20", Some(white)),
            Some(Rgb(223, 235, 251))
        );
        assert_eq!(Rgb::parse("linear-gradient(#fff, #000)", None), None);
        assert!((Rgb(0, 0, 0).contrast(white) - 21.0).abs() < 0.01);
    }

    /// The default theme's background, text, and blue, and white.
    #[test]
    fn colours_map_to_the_nearest_of_xterms_256() {
        assert_eq!(Rgb(0x13, 0x13, 0x13).xterm256(), 233);
        assert_eq!(Rgb(0xDE, 0xDE, 0xDE).xterm256(), 253);
        assert_eq!(Rgb(0x07, 0x7C, 0xFD).xterm256(), 33);
        assert_eq!(Rgb(0xF9, 0xF9, 0xF9).xterm256(), 231);
    }

    /// The terminal's own background takes the theme's as the terminal
    /// shows it, and `terminal` keeps the terminal's.
    #[test]
    fn the_terminal_takes_the_themes_background() {
        use termelon::caps::Rgb as Shown;
        let catalog = Catalog::load(None);
        let rgb = catalog.theme(DEFAULT, Depth::Rgb);
        assert_eq!(
            rgb.terminal_background(),
            Some(Shown::new(0x13, 0x13, 0x13))
        );
        // (xterm's nearest to #131313 is the gray 233, #121212.)
        let indexed = catalog.theme(DEFAULT, Depth::Ansi256);
        assert_eq!(indexed.background, Color::Indexed(233));
        assert_eq!(
            indexed.terminal_background(),
            Some(Shown::new(0x12, 0x12, 0x12))
        );
        assert_eq!(
            catalog.theme(TERMINAL, Depth::Rgb).terminal_background(),
            None
        );
        assert_eq!(
            catalog.theme(DEFAULT, Depth::Ansi16).terminal_background(),
            None
        );
    }

    /// The highlight blends dim text into the text's colour in 24-bit and
    /// 256 colours, and in the terminal's own colours it is dim or not.
    #[test]
    fn the_highlight_lights_dim_text_up_to_the_texts_colour() {
        let catalog = Catalog::load(None);
        let rgb = catalog.theme(DEFAULT, Depth::Rgb);
        assert_eq!(rgb.lit(0.0).fg, Some(rgb.dim));
        assert_eq!(rgb.lit(1.0).fg, Some(rgb.text));
        let between = rgb.lit(0.5).fg;
        assert!(matches!(between, Some(Color::Rgb(..))), "{between:?}");
        assert!(between != Some(rgb.dim) && between != Some(rgb.text));
        let indexed = catalog.theme(DEFAULT, Depth::Ansi256);
        assert_eq!(indexed.lit(0.0).fg, Some(indexed.dim));
        assert_eq!(indexed.lit(1.0).fg, Some(indexed.text));
        let terminal = Theme::terminal();
        assert_eq!(terminal.lit(0.2), terminal.dim());
        let lit = terminal.lit(0.8);
        assert_eq!(lit.fg, Some(terminal.text));
        assert!(lit.sub_modifier.contains(Modifier::DIM));
    }

    /// Every bundled variant reads, with its text, dim text, accent, and
    /// A theme colours code with its `highlight.syntax` styles, a name's
    /// own, else its first word's, else none (the text's colour), at the
    /// terminal's depth, and readable over a diff's tints. The `terminal`
    /// theme colours none.
    #[test]
    fn a_themes_code_colours_follow_its_syntax_styles() {
        let catalog = Catalog::load(None);
        let name = |name: &str| {
            crate::remote::protocol::HIGHLIGHT_NAMES
                .iter()
                .position(|known| *known == name)
                .unwrap()
        };
        let dark = catalog.theme("macOS Classic Dark", Depth::Rgb);
        assert!(dark.colours_code());
        let fg = |theme: &Theme, highlight: &str| theme.syntax(name(highlight), None);
        assert_eq!(
            fg(&dark, "keyword"),
            Some(Style::new().fg(Color::Rgb(0x87, 0xB1, 0xF6)))
        );
        // (`tag.doctype` takes `tag`'s, and `punctuation` has none.)
        assert_eq!(fg(&dark, "tag.doctype"), fg(&dark, "tag"));
        assert!(fg(&dark, "tag").is_some());
        assert_eq!(fg(&dark, "punctuation"), None);
        let comment = fg(&catalog.theme("macOS Classic Light", Depth::Rgb), "comment").unwrap();
        assert!(comment.add_modifier.is_empty() || comment.add_modifier == Modifier::ITALIC);
        // 256 colours paint the nearest of xterm's.
        let indexed = catalog.theme("macOS Classic Dark", Depth::Ansi256);
        assert_eq!(
            fg(&indexed, "keyword"),
            Some(Style::new().fg(Color::Indexed(Rgb(0x87, 0xB1, 0xF6).xterm256())))
        );
        // Over a diff's tint every name reads, and the text and the marks
        // that have no name's, as the terminal shows both in 24-bit colour
        // and in xterm's 256.
        let mut low = Vec::new();
        for depth in [Depth::Rgb, Depth::Ansi256] {
            for variant in catalog.families.iter().flat_map(|family| &family.variants) {
                let theme = Theme::of(variant, depth);
                for tint in [Tint::Removed, Tint::Added] {
                    let under = theme.tint(tint).and_then(|style| style.bg).and_then(rgb);
                    let under = under.expect("a tint the terminal shows");
                    // Every name's colour, and the text's and the colours of
                    // the numbers' marks where code has no colour of its own.
                    let names = 0..crate::remote::protocol::HIGHLIGHT_NAMES.len();
                    let roles = [
                        ("text", theme.text()),
                        ("error", theme.error()),
                        ("success", theme.success()),
                    ];
                    let styles = names
                        .filter_map(|at| Some((at.to_string(), theme.syntax(at, Some(tint))?)))
                        .chain(
                            roles.map(|(role, style)| (role.into(), theme.on_tint(style, tint))),
                        );
                    for (at, style) in styles {
                        let shown = style.fg.and_then(rgb).expect("a colour the terminal shows");
                        let ratio = shown.contrast(under);
                        if ratio < READABLE - 0.01 {
                            low.push(format!(
                                "{} {depth:?} {tint:?} {at} {ratio:.2}",
                                variant.name
                            ));
                        }
                    }
                }
            }
        }
        assert!(
            low.is_empty(),
            "{} pairs read poorly, as {:?}",
            low.len(),
            &low[..low.len().min(5)]
        );
        let terminal = Theme::terminal();
        assert!(!terminal.colours_code());
        assert_eq!(terminal.syntax(name("keyword"), None), None);
        assert_eq!(terminal.tint(Tint::Added), None);
    }

    /// warnings on its background, and the text on its filled accent.
    #[test]
    fn every_bundled_theme_gets_readable_roles() {
        let catalog = Catalog::load(None);
        assert!(catalog.warnings.is_empty(), "{:?}", catalog.warnings);
        let variants: Vec<&Variant> = catalog
            .families
            .iter()
            .flat_map(|family| &family.variants)
            .collect();
        assert_eq!(variants.len(), 71);
        for variant in variants {
            let roles = Roles::of(variant);
            let on = |color: Rgb, background: Rgb, what: &str| {
                let ratio = color.contrast(background);
                assert!(
                    ratio >= READABLE - 0.01,
                    "{}: {what} {color:?} on {background:?} is {ratio:.2}",
                    variant.name
                );
            };
            on(roles.text, roles.background, "text");
            on(roles.dim, roles.background, "dim");
            on(roles.accent, roles.background, "accent");
            on(roles.warning, roles.background, "warning");
            on(roles.error, roles.background, "error");
            on(roles.success, roles.background, "success");
            on(roles.on_fill, roles.fill, "text on the accent");
            on(roles.text, roles.selection, "text on a selection");
        }
    }

    /// The warning role is the theme's warning colour, else its yellow.
    #[test]
    fn the_warning_role_is_the_themes_warning_colour_else_its_yellow() {
        let catalog = Catalog::load(None);
        let warning = |name: &str| Roles::of(catalog.find(name).unwrap()).warning;
        // No warning colour, the yellow.
        assert_eq!(warning("macos classic dark"), Rgb(0xFF, 0xC6, 0x00));
        // The light theme's yellow is too faint for text, its warning colour is not.
        assert_eq!(warning("macOS Classic Light"), Rgb(0x82, 0x6E, 0x00));
    }

    /// A colour too faint for text keeps its hue as it is made readable.
    /// Adventure Time's red (3.0:1 on its background), lightened, is still
    /// red.
    #[test]
    fn faint_colours_keep_their_hue() {
        let catalog = Catalog::load(None);
        let roles = Roles::of(catalog.find("Adventure Time").unwrap());
        let Rgb(r, g, b) = roles.error;
        assert!(r > g && r > b, "{:?}", roles.error);
        assert!(roles.error.contrast(roles.background) >= READABLE);
    }

    /// macOS Classic Dark takes its link blue as the accent, and its
    /// primary blue with white text as the fill.
    #[test]
    fn the_default_theme_takes_its_blues_for_the_accent_and_the_fill() {
        let catalog = Catalog::load(None);
        let roles = Roles::of(catalog.find("macos classic dark").unwrap());
        assert_eq!(roles.background, Rgb(0x13, 0x13, 0x13));
        assert_eq!(roles.text, Rgb(0xDE, 0xDE, 0xDE));
        assert_eq!(roles.accent, Rgb(0x41, 0x9C, 0xFF));
        assert_eq!(roles.fill, Rgb(0x00, 0x6E, 0xE5));
        assert_eq!(roles.selection, Rgb(0x3F, 0x63, 0x8B));
        let light = Roles::of(catalog.find("macOS Classic Light").unwrap());
        assert_eq!(light.background, Rgb(0xF9, 0xF9, 0xF9));
        assert_eq!(light.text, Rgb(0, 0, 0));
        assert_eq!(light.accent, Rgb(0x00, 0x60, 0xDE));
        // The theme's selection is its blue at low alpha, blended.
        assert!(light.selection.contrast(light.background) > 1.1);
        assert_eq!(
            catalog.theme("nonsense", Depth::Rgb).name,
            "macOS Classic Dark"
        );
        assert_eq!(catalog.theme(DEFAULT, Depth::Ansi16), Theme::terminal());
        assert_eq!(
            catalog.theme(DEFAULT, Depth::Ansi256).background,
            Color::Indexed(233)
        );
    }

    #[test]
    fn the_users_themes_load_beside_the_bundled_and_bad_ones_are_reported() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(
            temp.path().join("mine.json"),
            r##"{"name": "Mine", "themes": [{"name": "Mine Dark", "mode": "dark",
                "colors": {"background": "#000000", "foreground": "#ffffff"}}]}"##,
        )
        .unwrap();
        std::fs::write(temp.path().join("broken.json"), "{").unwrap();
        std::fs::write(
            temp.path().join("bare.json"),
            r#"{"name": "Bare", "themes": [{"name": "Bare", "colors": {}}]}"#,
        )
        .unwrap();
        let catalog = Catalog::load(Some(temp.path()));
        assert!(catalog.find("mine dark").is_some());
        assert_eq!(catalog.warnings.len(), 2, "{:?}", catalog.warnings);
        let theme = catalog.theme("Mine Dark", Depth::Rgb);
        assert_eq!(theme.background, Color::Rgb(0, 0, 0));
        assert_eq!(catalog.names().last().unwrap().1, TERMINAL);
    }
}
