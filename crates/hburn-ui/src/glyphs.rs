//! Every non-ASCII character the interface types, and a check that the font
//! can actually draw them.
//!
//! egui bundles Ubuntu-Light, Hack, NotoEmoji and an icon font. Between them
//! the coverage is wide but arbitrary: `▶` is there, `⇥` is not. A character
//! that is missing renders as a tofu box, which looks exactly like a deliberate
//! square and so survives review — the align row shipped as six blank squares
//! before anyone noticed.
//!
//! Listing them in one place and checking at startup turns that from something
//! spotted in a screenshot into something reported the moment it is introduced.
//! Purely geometric icons are drawn rather than typeset (see the align buttons),
//! so this list is only for glyphs used as *text*.

/// Characters used in UI strings, with where they appear.
///
/// Add to this list whenever a non-ASCII character enters a label — the test at
/// the bottom of this file is what makes the list worth keeping.
pub const USED: &[(char, &str)] = &[
    ('−', "minus sign in jog buttons"),
    ('×', "bed dimensions in the status bar"),
    ('—', "em dash in status messages"),
    ('⌖', "home button in the jog pad"),
    ('⏷', "expanded layer disclosure"),
    (
        '⏵',
        "collapsed layer disclosure, and the Run/Resume buttons",
    ),
    ('⏸', "Pause button"),
    ('⏹', "Stop button"),
];

/// Log any character the font cannot draw.
///
/// A warning rather than a panic: a tofu box is ugly, not dangerous, and
/// refusing to start over a missing arrow would be worse than the arrow.
///
/// Call this from a frame, not from `App::new` — egui has no fonts at all until
/// the first `Context::run`, and asking earlier panics.
pub fn check_once(ctx: &egui::Context) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| check(ctx));
}

fn check(ctx: &egui::Context) {
    let font = egui::FontId::default();
    let missing: Vec<&(char, &str)> = USED
        .iter()
        // `fonts_mut`, not `fonts`: answering the question means loading the
        // glyph into the atlas, which is a mutation.
        .filter(|(c, _)| !ctx.fonts_mut(|f| f.has_glyph(&font, *c)))
        .collect();

    for (c, used_for) in &missing {
        log::warn!(
            "no glyph for {c:?} (U+{:04X}), used for {used_for} — it will draw as a tofu box",
            *c as u32
        );
    }
    if missing.is_empty() {
        log::debug!("all {} UI glyphs are drawable", USED.len());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_listed_glyph_is_drawable() {
        // egui has no fonts until a frame has run, so run one. Headless: no
        // window, no GPU, just enough of a context to load the atlas.
        let ctx = egui::Context::default();
        let _ = ctx.run_ui(egui::RawInput::default(), |_| {});

        let font = egui::FontId::default();
        let missing: Vec<char> = USED
            .iter()
            .map(|(c, _)| *c)
            .filter(|c| !ctx.fonts_mut(|f| f.has_glyph(&font, *c)))
            .collect();

        assert!(
            missing.is_empty(),
            "these render as tofu boxes: {missing:?} — pick a character egui's \
             bundled fonts actually have, or draw the icon instead"
        );
    }

    #[test]
    fn the_check_can_actually_detect_a_missing_glyph() {
        // Without a control, the test above would keep passing if `has_glyph`
        // ever started answering true for everything.
        //
        // If this fails because egui gained wider coverage, that is a real
        // change worth knowing about — swap in another absent character.
        let ctx = egui::Context::default();
        let _ = ctx.run_ui(egui::RawInput::default(), |_| {});

        // U+2302 HOUSE: what the jog pad's home button used, and a tofu box.
        assert!(
            !ctx.fonts_mut(|f| f.has_glyph(&egui::FontId::default(), '⌂')),
            "expected U+2302 to be absent"
        );
    }
}
