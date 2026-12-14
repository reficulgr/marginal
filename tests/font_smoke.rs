//! Headless smoke: the embedded typewriter face must parse and layout.

#[path = "../src/theme.rs"]
mod theme;

use egui::*;

fn frame(ctx: &Context, input: RawInput, draw: impl FnOnce(&mut Ui)) {
    let mut draw = Some(draw);
    let mut out = ctx.run_ui(input, move |ui| {
        if let Some(d) = draw.take() {
            d(ui);
        }
    });
    // consume the frame's texture deltas (the embedded face's atlas lives
    // there): dropping them unapplied panics the epaint texture pool
    out.textures_delta.clear();
}

#[test]
fn typewriter_font_parses_and_layouts() {
    let ctx = Context::default();
    theme::register_fonts(&ctx);
    let mut input = RawInput::default();
    let mut sizes_out = None;
    for pass in 0..3 {
        frame(&ctx, input.take(), |ui| {
            let g = theme::layout_typewriter(ui, "A man may imagine things", 200.0, Color32::BLACK);
            let e = theme::layout_typewriter(
                ui,
                "understand things that are true, for if the things be false, the apprehension of them is something else entirely",
                200.0,
                Color32::BLACK,
            );
            if pass == 2 {
                sizes_out = Some((g.size(), e.size()));
            }
        });
    }
    let (gsize, esize) = sizes_out.expect("third pass captured sizes");
    assert!(gsize.x > 0.0 && gsize.y > 0.0, "basic galley sized {gsize:?}");
    assert!(esize.x > 0.0 && esize.y > 0.0, "excerpt galley sized {esize:?}");
    // the FULL passage lays out: a long quote must exceed two rows
    // (no clipping in the strip)
    assert!(
        esize.y > 2.0 * theme::TYPEWRITER_LEADING,
        "long passage stays full-length: {esize:?}"
    );
}
