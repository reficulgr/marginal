//! Text-layer probe: exercises the real extraction + selection mapping
//! path against a file, outside the GUI. Dev tool, not shipped.
//!
//!   cargo run --release --bin textprobe -- <pdf> [page]
//!
//! Prints the page's text-layer line boxes and a mapping under a fixed
//! selection band, so text-anchoring can be debugged without the desk.

#[path = "../pdf.rs"]
#[allow(dead_code)] // the probe uses only part of the worker machinery
mod pdf;

// pdf.rs reaches for two pure path helpers out of the app's store module —
// the probe only needs them to exist for compilation (the library itself
// is found through MARGINAL_PDFIUM_LIB below).
mod store {
    pub fn data_dir() -> std::path::PathBuf {
        std::env::var("HOME")
            .map(|h| {
                std::path::PathBuf::from(h)
                    .join(".local")
                    .join("share")
                    .join("marginal")
            })
            .unwrap_or_default()
    }
    pub fn legacy_data_dir() -> std::path::PathBuf {
        data_dir().join("glossa")
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        eprintln!("usage: textprobe <pdf> [page]");
        std::process::exit(1);
    }
    if let Ok(home) = std::env::var("HOME") {
        // edition 2024 marks set_var unsafe; single-threaded probe startup
        // makes it sound here
        unsafe {
            std::env::set_var(
                "MARGINAL_PDFIUM_LIB",
                format!("{home}/.local/share/marginal/pdfium/libpdfium.so"),
            );
        }
    }
    let path = std::path::PathBuf::from(&args[1]);
    let page: u32 = args.get(2).map(|s| s.parse().unwrap()).unwrap_or(1);
    let doc = pdf::OpenDoc::open(&path).expect("open");
    let all_lines: Vec<[f32; 4]> =
        doc.text_lines(page - 1).expect("text_lines").iter().map(|l| l.quad).collect();
    println!("page {}: {} text lines", page, all_lines.len());
    for q in all_lines.iter().take(12) {
        println!(
            "  quad [{:.3} {:.3} {:.3} {:.3}]",
            q[0], q[1], q[2], q[3]
        );
    }
    if all_lines.is_empty() {
        println!("  (no text layer — a scan; selection falls back to click-to-place)");
        return;
    }
    // map a band across the page's first half: patch each touched line
    // exactly the way the desk clips a drag
    let band = [0.05, 0.10, 0.95, 0.45];
    let patches: Vec<[f32; 4]> = all_lines
        .iter()
        .filter(|q| q[2] >= band[0] && q[0] <= band[2] && q[3] >= band[1] && q[1] <= band[3])
        .map(|q| {
            [
                q[0].max(band[0]),
                q[1].max(band[1]),
                q[2].min(band[2]),
                q[3].min(band[3]),
            ]
        })
        .collect();
    println!("{} patches in the sweep band", patches.len());
    match doc.map_selection(page - 1, &patches) {
        Ok(Some(s)) => println!(
            "→ chars {}..{}, {} clipped lines, quote {:?}",
            s.start,
            s.end,
            s.lines.len(),
            s.quote.chars().take(120).collect::<String>()
        ),
        Ok(None) => println!("→ nothing mapped"),
        Err(e) => println!("→ error: {e}"),
    }
}
