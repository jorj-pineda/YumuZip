//! Fallback fonts loaded on demand for characters Inter lacks.
//!
//! egui's built-in fonts have no CJK glyphs, so a title like "うっせぇわ" drew
//! as empty boxes. Like Spotifast, YumuZip borrows fonts the system already
//! has rather than shipping them: nothing added to the download, no font
//! licence to carry. If none is installed, text looks as it did before.
//!
//! Each font's whole file stays in memory (Yu Gothic is 14 MB, Malgun Gothic
//! 13 MB, Microsoft YaHei 19 MB, Segoe UI 1 MB; macOS's Hiragino W3 8 MB,
//! Apple SD Gothic Neo 55 MB, Hiragino Sans GB 24 MB, Geneva 0.7 MB), so every
//! system fallback loads only once a title, name, lyric or search query
//! actually needs it (see [`notice`]). For CJK ideographs the Japanese font is
//! tried first because its kanji cover much of Chinese too, and on Linux
//! Noto Sans CJK covers Japanese, Chinese and Korean in one file.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::Duration;

use eframe::egui;

const NAME: &str = "cjk-fallback";

/// How far to lower Hiragino, as a share of the text size. egui lines each
/// font up by its own ascent, and Hiragino's taller one left Japanese sitting
/// above the Latin text beside it; this puts it on Inter's baseline. Measured
/// by screenshot on macOS. Linux's fonts are left where they fall, since the
/// same drop pushes Noto Sans CJK out of the bottom of the search field.
const HIRAGINO_DROP: f32 = 0.2;

/// The same for Yu Gothic, Windows' Japanese font, which egui left about 0.3
/// of the text size above Inter's baseline (4 px at 13 pt). Measured from
/// egui's own layout on Windows 11 at 13, 14, 20 and 28 pt: with this drop the
/// baselines meet, as MS Gothic's do untouched. Meiryo, used only when Yu
/// Gothic is missing, sits about 1 px high and is left as it is.
const YU_GOTHIC_DROP: f32 = 0.3;

/// The font family page titles and headings use, once [`install`] has run.
const SEMIBOLD: &str = "semibold";

/// Inter for text, as in Spotifast: Regular for reading and SemiBold for
/// headings. Both are built into the binary (about 830 KB together), so this
/// reads nothing from disk. Inter is under the SIL Open Font License; see
/// assets/fonts/Inter-LICENSE.txt.
pub fn install(ctx: &egui::Context) {
    ctx.set_fonts(definitions());
    ctx.data_mut(|data| data.insert_temp(installed_id(), true));
}

fn definitions() -> egui::FontDefinitions {
    let mut fonts = egui::FontDefinitions::default();
    for (name, bytes) in [
        (
            "inter",
            &include_bytes!("../assets/fonts/Inter-Regular.ttf")[..],
        ),
        (
            "inter-semibold",
            &include_bytes!("../assets/fonts/Inter-SemiBold.ttf")[..],
        ),
    ] {
        fonts
            .font_data
            .insert(name.into(), Arc::new(egui::FontData::from_static(bytes)));
    }
    let proportional = fonts
        .families
        .entry(egui::FontFamily::Proportional)
        .or_default();
    proportional.insert(0, "inter".into());
    // egui's own fonts stay behind Inter for the symbols and emoji it lacks.
    let mut semibold = vec!["inter-semibold".to_string()];
    semibold.extend(proportional.iter().skip(1).cloned());
    fonts
        .families
        .insert(egui::FontFamily::Name(SEMIBOLD.into()), semibold);
    fonts
}

fn installed_id() -> egui::Id {
    egui::Id::new("yumu-inter-installed")
}

/// The family for headings: SemiBold Inter once [`install`] has run, else the
/// ordinary family (as in tests, where asking egui for a family it was never
/// given would panic).
pub fn heading_family(ctx: &egui::Context) -> egui::FontFamily {
    if ctx.data(|data| data.get_temp::<bool>(installed_id()).unwrap_or(false)) {
        egui::FontFamily::Name(SEMIBOLD.into())
    } else {
        egui::FontFamily::Proportional
    }
}

/// An installed font that covers Japanese kana and kanji.
struct Candidate {
    path: PathBuf,
    /// A `.ttc` holds several faces; this picks one.
    index: u32,
    /// How far to lower it, as a share of the text size.
    drop: f32,
}

impl Candidate {
    fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            index: 0,
            drop: 0.0,
        }
    }
}

/// Installed fonts that cover Japanese (and, on Linux, all CJK), best first.
fn japanese_candidates() -> Vec<Candidate> {
    let mut found = Vec::new();
    if cfg!(target_os = "macos") {
        found.push(Candidate {
            drop: HIRAGINO_DROP,
            ..Candidate::new("/System/Library/Fonts/ヒラギノ角ゴシック W3.ttc")
        });
        found.push(Candidate::new("/System/Library/Fonts/Hiragino Sans GB.ttc"));
    } else if cfg!(target_os = "windows") {
        let windows = std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into());
        let fonts = Path::new(&windows).join("Fonts");
        found.push(Candidate {
            drop: YU_GOTHIC_DROP,
            ..Candidate::new(fonts.join("YuGothR.ttc"))
        });
        for file in ["meiryo.ttc", "msgothic.ttc"] {
            found.push(Candidate::new(fonts.join(file)));
        }
    } else {
        // Noto Sans CJK's first face is the Japanese one. The folders are
        // Debian and Ubuntu's, Arch's, then Fedora's (current, then older).
        for dir in [
            "/usr/share/fonts/opentype/noto",
            "/usr/share/fonts/noto-cjk",
            "/usr/share/fonts/google-noto-sans-cjk-fonts",
            "/usr/share/fonts/google-noto-cjk",
        ] {
            found.push(Candidate::new(
                Path::new(dir).join("NotoSansCJK-Regular.ttc"),
            ));
        }
        // Fedora's default install has only the variable-weight build, whose
        // collection keeps the same order: Japanese first.
        found.push(Candidate::new(
            "/usr/share/fonts/google-noto-sans-cjk-vf-fonts/NotoSansCJK-VF.ttc",
        ));
        found.push(Candidate::new(
            "/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf",
        ));
    }
    found
}

/// A loaded fallback font, keyed by its [`Extra`] slot and candidate index so
/// multiple candidates in the same slot (e.g. Yu Gothic and Meiryo) can load
/// on demand while preserving canonical priority order.
struct LoadedFont {
    extra: Extra,
    candidate_index: usize,
    data: Arc<egui::FontData>,
}

/// Builds font definitions with every loaded [`Extra`] placed behind the
/// built-in fonts in canonical `(Extra::priority, candidate_index)` order,
/// regardless of which script or candidate triggered a load first.
fn definitions_with(loaded: &[LoadedFont]) -> egui::FontDefinitions {
    let mut fonts = definitions();
    let mut ordered: Vec<&LoadedFont> = loaded.iter().collect();
    ordered.sort_by_key(|entry| (entry.extra.priority(), entry.candidate_index));
    for entry in ordered {
        let name = if entry.candidate_index == 0 {
            entry.extra.name().to_string()
        } else {
            format!("{}-{}", entry.extra.name(), entry.candidate_index)
        };
        fonts
            .font_data
            .insert(name.clone(), Arc::clone(&entry.data));
        for family in [
            egui::FontFamily::Proportional,
            egui::FontFamily::Monospace,
            egui::FontFamily::Name(SEMIBOLD.into()),
        ] {
            fonts.families.entry(family).or_default().push(name.clone());
        }
    }
    fonts
}

/// A font loaded only once text needs it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Extra {
    Japanese,
    Chinese,
    Korean,
    /// Letters and symbols outside the fonts above, such as the saltillo
    /// (Ꞌ) some channel names use.
    Other,
}

impl Extra {
    /// Order in which extras are searched when loading a missing glyph:
    /// `Other` (1 MB) runs before `Japanese` (14+ MB) so non-CJK characters
    /// like `Ꞌ` load Segoe UI without touching Yu Gothic, while symbols Segoe
    /// UI lacks (like `♭`) still fall through to `Japanese`; `Japanese` runs
    /// before `Chinese` so shared kanji avoid loading Microsoft YaHei.
    const SEARCH_ORDER: [Extra; 4] = [Extra::Other, Extra::Japanese, Extra::Chinese, Extra::Korean];

    /// Canonical fallback priority in egui's font families, independent of
    /// load order.
    fn priority(self) -> usize {
        match self {
            Extra::Japanese => 0,
            Extra::Chinese => 1,
            Extra::Korean => 2,
            Extra::Other => 3,
        }
    }

    /// The fonts that might draw `c`, in the order to try them.
    fn for_char(c: char) -> &'static [Self] {
        match u32::from(c) {
            // Hiragana, Katakana, Katakana Phonetic Extensions, Halfwidth Katakana.
            0x3040..=0x30FF | 0x31F0..=0x31FF | 0xFF65..=0xFF9F => &[Extra::Japanese],
            // Hangul: macOS and Windows keep a separate Korean font; Linux's
            // Noto Sans CJK (under `Extra::Japanese`) covers Korean too.
            0x1100..=0x11FF
            | 0x3130..=0x318F
            | 0xA960..=0xA97F
            | 0xAC00..=0xD7FF
            | 0xFFA0..=0xFFDC => {
                if cfg!(any(target_os = "macos", target_os = "windows")) {
                    &[Extra::Korean]
                } else {
                    &[Extra::Japanese]
                }
            }
            // CJK ideographs, CJK punctuation/symbols/compatibility/vertical
            // forms (e.g. `㈱`, `㌀`, `︙`), and fullwidth ASCII/symbols (e.g.
            // `～` in `Ado ～ Live ～`): Japanese covers most of them (and Noto
            // Sans CJK on Linux covers all of them); fall back to the
            // Simplified Chinese font only if a glyph is still missing.
            0x2E80..=0x303F
            | 0x3190..=0x31EF
            | 0x3200..=0x33FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0xFE10..=0xFE1F
            | 0xFE30..=0xFE6F
            | 0xFF01..=0xFF64
            | 0xFFE0..=0xFFEE
            | 0x20000..=0x3FFFF => &[Extra::Japanese, Extra::Chinese],
            // Try the lightweight system symbol font first, then fall back to
            // the CJK font for symbols it lacks (such as `♭` in Yu Gothic).
            _ => &[Extra::Other, Extra::Japanese],
        }
    }

    fn name(self) -> &'static str {
        match self {
            Extra::Japanese => NAME,
            Extra::Korean => "korean-fallback",
            Extra::Chinese => "chinese-fallback",
            Extra::Other => "other-fallback",
        }
    }

    /// Installed fonts for it, best first. None where another font already
    /// covers it (Noto Sans CJK on Linux) or none is known.
    fn candidates(self) -> Vec<Candidate> {
        if self == Extra::Japanese {
            return japanese_candidates();
        }
        if cfg!(target_os = "macos") {
            match self {
                Extra::Japanese => unreachable!(),
                Extra::Korean => vec![Candidate::new("/System/Library/Fonts/AppleSDGothicNeo.ttc")],
                Extra::Chinese => {
                    vec![Candidate::new("/System/Library/Fonts/Hiragino Sans GB.ttc")]
                }
                // Geneva (0.7 MB, on every Mac) has the saltillo and other
                // Latin letters Inter lacks, like Segoe UI on Windows.
                Extra::Other => vec![Candidate::new("/System/Library/Fonts/Geneva.ttf")],
            }
        } else if cfg!(target_os = "windows") {
            let windows = std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into());
            let fonts = Path::new(&windows).join("Fonts");
            // These sit a little below Inter's baseline (0 to 2 px at 13 to
            // 28 pt, measured from egui's layout on Windows 11), so they are
            // raised by that share of the text size.
            let (file, raise) = match self {
                Extra::Japanese => unreachable!(),
                Extra::Korean => ("malgun.ttf", 0.06),
                Extra::Chinese => ("msyh.ttc", 0.04),
                Extra::Other => ("segoeui.ttf", 0.06),
            };
            vec![Candidate {
                drop: -raise,
                ..Candidate::new(fonts.join(file))
            }]
        } else {
            match self {
                Extra::Japanese => unreachable!(),
                Extra::Korean | Extra::Chinese => Vec::new(),
                // DejaVu Sans: Debian and Ubuntu's, Arch's, then Fedora's.
                Extra::Other => [
                    "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
                    "/usr/share/fonts/TTF/DejaVuSans.ttf",
                    "/usr/share/fonts/dejavu-sans-fonts/DejaVuSans.ttf",
                ]
                .into_iter()
                .map(Candidate::new)
                .collect(),
            }
        }
    }
}

/// Where [`notice`] sends text, once [`install_fallback`] has started.
static NOTICED: OnceLock<mpsc::Sender<String>> = OnceLock::new();

/// Set once the fonts thread has stopped listening, so [`notice`] stops
/// copying text for it.
static STOPPED: AtomicBool = AtomicBool::new(false);

/// Characters already sent to the fonts thread. Each is sent once, so what
/// waits for the thread is bounded by the distinct characters seen, and none
/// is ever dropped.
static SENT: Mutex<Option<HashSet<char>>> = Mutex::new(None);

/// Tells the fonts thread about text that is about to be shown, so a font
/// that can draw it is loaded if none is yet. Cheap: plain ASCII, the bulk
/// of it, is skipped here, and nothing is sent before the app has started.
pub fn notice(text: &str) {
    if text.is_ascii() || STOPPED.load(Ordering::Relaxed) {
        return;
    }
    let Some(sender) = NOTICED.get() else {
        return;
    };
    let fresh: String = {
        let mut sent = SENT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let sent = sent.get_or_insert_with(HashSet::new);
        text.chars()
            .filter(|c| !c.is_ascii() && sent.insert(*c))
            .collect()
    };
    if !fresh.is_empty() {
        let _ = sender.send(fresh);
    }
}

/// Characters in `text` that no loaded font draws, skipping `skip`. egui's
/// check also calls a character missing when the face that draws its
/// replacement box draws it (some symbols and emoji), so the fonts thread
/// still checks a candidate has the character before loading it.
fn missing(ctx: &egui::Context, text: &str, skip: &HashSet<char>) -> Vec<char> {
    let font = egui::FontId::proportional(14.0);
    let mut missing = Vec::new();
    for c in text.chars() {
        // Ideographic space (U+3000) is whitespace but Inter lacks it, so it
        // still needs a CJK fallback instead of drawing a replacement box.
        if c.is_ascii()
            || (c.is_whitespace() && c != '\u{3000}')
            || c.is_control()
            || skip.contains(&c)
            || missing.contains(&c)
        {
            continue;
        }
        if !ctx.fonts_mut(|fonts| fonts.has_glyph(&font, c)) {
            missing.push(c);
        }
    }
    missing
}

/// The first candidate that has a glyph for any of `chars`.
/// The characters a font file has, as sorted ranges: a few kilobytes even
/// for a CJK font, so a file read once need not be read again to learn it
/// lacks a character.
struct Coverage(Vec<(u32, u32)>);

impl Coverage {
    fn of(charmap: &skrifa::charmap::Charmap<'_>) -> Self {
        let mut ranges: Vec<(u32, u32)> = Vec::new();
        let mut codes: Vec<u32> = charmap.mappings().map(|(code, _)| code).collect();
        codes.sort_unstable();
        for code in codes {
            match ranges.last_mut() {
                Some((_, end)) if code <= *end + 1 => *end = (*end).max(code),
                _ => ranges.push((code, code)),
            }
        }
        Self(ranges)
    }

    fn has(&self, c: char) -> bool {
        let code = u32::from(c);
        let i = self.0.partition_point(|&(_, end)| end < code);
        self.0.get(i).is_some_and(|&(start, _)| start <= code)
    }
}

/// The first candidate not already in `skip_indices` that has a glyph for any
/// of `chars`, returning its candidate index and font data. What each file read
/// covers is kept in `known`, so a file that lacks them is not read again for
/// the next character.
fn read_covering(
    candidates: &[Candidate],
    chars: &[char],
    skip_indices: &[usize],
    known: &mut std::collections::HashMap<PathBuf, Coverage>,
) -> Option<(usize, egui::FontData)> {
    use skrifa::MetadataProvider;
    candidates
        .iter()
        .enumerate()
        .find_map(|(index, candidate)| {
            if skip_indices.contains(&index) {
                return None;
            }
            if let Some(coverage) = known.get(&candidate.path)
                && !chars.iter().any(|&c| coverage.has(c))
            {
                return None;
            }
            let bytes = std::fs::read(&candidate.path).ok()?;
            let face = skrifa::FontRef::from_index(&bytes, candidate.index).ok()?;
            let coverage = Coverage::of(&face.charmap());
            let covers = chars.iter().any(|&c| coverage.has(c));
            known.insert(candidate.path.clone(), coverage);
            if !covers {
                return None;
            }
            // egui copies owned bytes for itself, so a font would be in memory
            // twice. It shares static ones. Leaking them loses nothing: a
            // loaded font stays until the app quits, and loads only once.
            let mut font = egui::FontData::from_static(bytes.leak());
            font.index = candidate.index;
            font.tweak.y_offset_factor = candidate.drop;
            Some((index, font))
        })
}

/// Waits until egui has finished `passes` more passes from `since`, asking
/// for them, so fonts added before then are in use. Checks every 50 ms, and
/// only while the fonts thread has something to wait for.
fn wait_for_passes(ctx: &egui::Context, since: u64, passes: u64) {
    while ctx.cumulative_pass_nr() < since + passes {
        ctx.request_repaint();
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Applies `loaded` in canonical priority order and waits until egui uses
/// them: `set_fonts` takes effect at the start of the pass after the one
/// running now.
fn apply_and_wait(ctx: &egui::Context, loaded: &[LoadedFont]) {
    ctx.set_fonts(definitions_with(loaded));
    ctx.request_repaint();
    // Read after setting: a pass that started before the update may still end.
    let since = ctx.cumulative_pass_nr();
    wait_for_passes(ctx, since, 2);
}

/// Starts the fonts thread. Nothing is read from disk until [`notice`]d text
/// needs a character no loaded font draws; then each [`Extra`] font loads on
/// demand. Glyph checks wait for egui's first pass, since its fonts do not
/// exist before it.
pub fn install_fallback(ctx: &egui::Context) {
    let (sender, receiver) = mpsc::channel::<String>();
    let ctx = ctx.clone();
    let spawned = std::thread::Builder::new()
        .name("yumu-fonts".into())
        .spawn(move || {
            wait_for_passes(&ctx, 0, 1);
            let mut loaded: Vec<LoadedFont> = Vec::new();
            // Characters no candidate has, or that a loaded font lacks.
            let mut hopeless = HashSet::new();
            let mut known = std::collections::HashMap::new();
            for text in receiver {
                let mut chars = missing(&ctx, &text, &hopeless);
                for extra in Extra::SEARCH_ORDER {
                    if chars.is_empty() {
                        break;
                    }
                    let candidates = extra.candidates();
                    loop {
                        let wanted: Vec<char> = chars
                            .iter()
                            .copied()
                            .filter(|&c| Extra::for_char(c).contains(&extra))
                            .collect();
                        if wanted.is_empty() {
                            break;
                        }
                        let skip_indices: Vec<usize> = loaded
                            .iter()
                            .filter(|entry| entry.extra == extra)
                            .map(|entry| entry.candidate_index)
                            .collect();
                        match read_covering(&candidates, &wanted, &skip_indices, &mut known) {
                            Some((candidate_index, font)) => {
                                loaded.push(LoadedFont {
                                    extra,
                                    candidate_index,
                                    data: Arc::new(font),
                                });
                                apply_and_wait(&ctx, &loaded);
                                // Re-check what is still missing so one font
                                // covering shared glyphs avoids loading another.
                                chars = missing(&ctx, &text, &hopeless);
                            }
                            None => {
                                hopeless.extend(
                                    wanted
                                        .into_iter()
                                        .filter(|&c| Extra::for_char(c).last() == Some(&extra)),
                                );
                                break;
                            }
                        }
                    }
                }
            }
            STOPPED.store(true, Ordering::Relaxed);
        });
    // Without the thread, text simply stays as it was.
    if spawned.is_ok() {
        let _ = NOTICED.set(sender);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headings_use_semibold_inter_once_installed() {
        let ctx = egui::Context::default();
        assert_eq!(heading_family(&ctx), egui::FontFamily::Proportional);
        install(&ctx);
        crate::theme::apply(&ctx, &crate::theme::Palette::dark());
        let heading = ctx.global_style().text_styles[&egui::TextStyle::Heading].clone();
        assert_eq!(heading.family, egui::FontFamily::Name(SEMIBOLD.into()));
        // Inter comes first, and egui's built-in fonts stay behind it for
        // symbols, monospace, and emoji Inter lacks.
        let fonts = definitions();
        assert_eq!(fonts.families[&heading.family][0], "inter-semibold");
        assert_eq!(fonts.families[&egui::FontFamily::Proportional][0], "inter");
        assert!(fonts.font_data.contains_key("Ubuntu-Light"));
        assert!(fonts.font_data.contains_key("Hack"));
        // Drawing a heading in the family must not panic: egui knows it.
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.heading("Liked Music");
        });
        output.textures_delta.clear();
    }

    #[test]
    fn only_letters_no_loaded_font_draws_ask_for_a_font() {
        assert_eq!(Extra::for_char('う'), &[Extra::Japanese]);
        assert_eq!(Extra::for_char('ア'), &[Extra::Japanese]);
        assert_eq!(Extra::for_char('这'), &[Extra::Japanese, Extra::Chinese]);
        assert_eq!(Extra::for_char('～'), &[Extra::Japanese, Extra::Chinese]);
        assert_eq!(Extra::for_char('（'), &[Extra::Japanese, Extra::Chinese]);
        assert_eq!(Extra::for_char('㈱'), &[Extra::Japanese, Extra::Chinese]);
        assert_eq!(Extra::for_char('㌀'), &[Extra::Japanese, Extra::Chinese]);
        assert_eq!(
            Extra::for_char('\u{3000}'),
            &[Extra::Japanese, Extra::Chinese]
        );
        assert_eq!(
            Extra::for_char('\u{FE19}'),
            &[Extra::Japanese, Extra::Chinese]
        );
        assert_eq!(
            Extra::for_char('\u{A78B}'),
            &[Extra::Other, Extra::Japanese]
        );
        assert_eq!(Extra::for_char('♭'), &[Extra::Other, Extra::Japanese]);
        if cfg!(any(target_os = "macos", target_os = "windows")) {
            assert_eq!(Extra::for_char('가'), &[Extra::Korean]);
        } else {
            assert_eq!(Extra::for_char('가'), &[Extra::Japanese]);
        }

        let ctx = egui::Context::default();
        install(&ctx);
        ctx.run_ui(egui::RawInput::default(), |_| {})
            .textures_delta
            .clear();
        // Inter draws é and the middle dot; nothing draws the others yet,
        // including ideographic space (U+3000).
        let text = "Ado · é う\u{3000}가나 Ꞌꞌ 가";
        assert_eq!(
            missing(&ctx, text, &HashSet::new()),
            ['う', '\u{3000}', '가', '나', 'Ꞌ', 'ꞌ']
        );
        let skip = HashSet::from(['가', '나']);
        assert_eq!(missing(&ctx, text, &skip), ['う', '\u{3000}', 'Ꞌ', 'ꞌ']);
        assert!(missing(&ctx, "Ado · é", &HashSet::new()).is_empty());
    }

    /// A title noticed before egui's first pass must not stop the fonts
    /// thread: it waits for the pass, then loads the system's small Latin
    /// font for the saltillo (Segoe UI, or Geneva on macOS) and the Japanese
    /// font on demand.
    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn text_noticed_before_the_first_pass_still_gets_its_font() {
        let ctx = egui::Context::default();
        install(&ctx);
        install_fallback(&ctx);
        notice("ꞋꞌꞋꞌ うっせぇわ");
        let font = egui::FontId::proportional(14.0);
        let mut drawn = false;
        for _ in 0..200 {
            ctx.run_ui(egui::RawInput::default(), |_| {})
                .textures_delta
                .clear();
            if ctx.fonts_mut(|fonts| fonts.has_glyph(&font, 'Ꞌ') && fonts.has_glyph(&font, 'う'))
            {
                drawn = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(drawn, "the saltillo or kana never got a font");
    }

    #[test]
    fn a_font_is_read_only_when_it_has_a_wanted_character() {
        let windows = std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into());
        let segoe = Path::new(&windows).join("Fonts").join("segoeui.ttf");
        if !segoe.exists() {
            return;
        }
        let candidates = [Candidate::new(segoe)];
        let mut known = std::collections::HashMap::new();
        assert!(read_covering(&candidates, &['\u{A78B}'], &[], &mut known).is_some());
        assert!(read_covering(&candidates, &['\u{A78B}'], &[0], &mut known).is_none());
        assert!(read_covering(&candidates, &['가'], &[], &mut known).is_none());
        assert!(
            known
                .values()
                .all(|c| c.has('\u{A78B}') && !c.has('가') && c.has('A'))
        );
    }

    #[test]
    fn a_loaded_font_is_in_memory_once() {
        let inter = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/fonts/Inter-Regular.ttf");
        let mut known = std::collections::HashMap::new();
        let (_, font) = read_covering(&[Candidate::new(inter)], &['A'], &[], &mut known).unwrap();
        // egui clones the data to keep its own: the clone must share the bytes.
        assert_eq!(font.clone().font.as_ptr(), font.font.as_ptr());
    }

    #[test]
    fn fallback_priority_stays_canonical_regardless_of_load_order() {
        let dummy = Arc::new(egui::FontData::from_static(b""));
        let defs = definitions_with(&[
            LoadedFont {
                extra: Extra::Chinese,
                candidate_index: 0,
                data: Arc::clone(&dummy),
            },
            LoadedFont {
                extra: Extra::Japanese,
                candidate_index: 1,
                data: Arc::clone(&dummy),
            },
            LoadedFont {
                extra: Extra::Japanese,
                candidate_index: 0,
                data: Arc::clone(&dummy),
            },
        ]);
        for family in [
            egui::FontFamily::Proportional,
            egui::FontFamily::Monospace,
            egui::FontFamily::Name(SEMIBOLD.into()),
        ] {
            let names = &defs.families[&family];
            let jp0 = names
                .iter()
                .position(|n| n == Extra::Japanese.name())
                .expect("primary japanese fallback present");
            let jp1 = names
                .iter()
                .position(|n| n == &format!("{}-1", Extra::Japanese.name()))
                .expect("secondary japanese fallback present");
            let zh = names
                .iter()
                .position(|n| n == Extra::Chinese.name())
                .expect("chinese fallback present");
            assert!(
                jp0 < jp1 && jp1 < zh,
                "Japanese candidates must stay in order ahead of Chinese in {family:?}"
            );
        }
    }
}
