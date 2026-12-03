//! Minimal Linux shell for X11 and Wayland. Run with `cargo run -p browser-linux`.
//!
//! The window, toolbar, and page rendering come from the shared
//! `browser-shell` crate; this crate only describes the Linux window, which
//! keeps the desktop's own decorations, and finds system fonts for the
//! toolbar and page text.

#![forbid(unsafe_code)]

#[cfg(target_os = "linux")]
fn main() -> Result<(), winit::error::EventLoopError> {
    browser_shell::run(browser_shell::Platform {
        // Keep the desktop's own decorations: the window manager (or, on
        // Wayland compositors without server-side decorations, winit's
        // Adwaita-style client-side frame) provides the titlebar, its
        // buttons, and the resize borders above and around the toolbar.
        configure_window: |attributes| attributes,
        window_created: |_| {},
        window_changed: |_| false,
        ui_font_files: linux::ui_font_files,
        page_font_files: linux::page_font_files,
        page_font_faces: linux::page_font_faces,
        window_controls_inset: 0.0,
    })
}

#[cfg(target_os = "linux")]
mod linux {
    use std::path::PathBuf;
    use std::process::Command;

    /// Font files to try for toolbar text, best first: the desktop's
    /// configured sans-serif font from fontconfig, then common distribution
    /// fonts at their usual locations.
    pub fn ui_font_files() -> Vec<PathBuf> {
        let mut files: Vec<PathBuf> = fontconfig_match("sans-serif").into_iter().collect();
        files.extend(
            [
                // Fedora and other Noto-based desktops.
                "/usr/share/fonts/google-noto/NotoSans-Regular.ttf",
                "/usr/share/fonts/noto/NotoSans-Regular.ttf",
                "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
                // Debian and Ubuntu.
                "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
                "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
                // Fedora and Arch.
                "/usr/share/fonts/dejavu-sans-fonts/DejaVuSans.ttf",
                "/usr/share/fonts/liberation-sans/LiberationSans-Regular.ttf",
                "/usr/share/fonts/TTF/DejaVuSans.ttf",
            ]
            .into_iter()
            .map(PathBuf::from),
        );
        files
    }

    /// Font files to try for page text, best first: the desktop's
    /// configured serif font from fontconfig, matching the serif default of
    /// other browsers, then common distribution serif fonts, then the
    /// toolbar's sans-serif candidates as a last resort.
    pub fn page_font_files() -> Vec<PathBuf> {
        let mut files: Vec<PathBuf> = fontconfig_match("serif").into_iter().collect();
        files.extend(
            [
                // Metric-compatible with Times New Roman (Debian, Ubuntu,
                // Fedora, Arch).
                "/usr/share/fonts/truetype/liberation/LiberationSerif-Regular.ttf",
                "/usr/share/fonts/liberation-serif/LiberationSerif-Regular.ttf",
                "/usr/share/fonts/liberation/LiberationSerif-Regular.ttf",
                // Noto-based desktops.
                "/usr/share/fonts/google-noto/NotoSerif-Regular.ttf",
                "/usr/share/fonts/noto/NotoSerif-Regular.ttf",
                "/usr/share/fonts/truetype/noto/NotoSerif-Regular.ttf",
                // DejaVu (Debian, Ubuntu, Fedora, Arch).
                "/usr/share/fonts/truetype/dejavu/DejaVuSerif.ttf",
                "/usr/share/fonts/dejavu-serif-fonts/DejaVuSerif.ttf",
                "/usr/share/fonts/TTF/DejaVuSerif.ttf",
            ]
            .into_iter()
            .map(PathBuf::from),
        );
        files.extend(ui_font_files());
        files
    }

    /// The installed faces for the families page text can name.
    ///
    /// The generic families (`sans-serif`, `serif`, `monospace`) use the
    /// desktop's configured fonts from fontconfig, falling back to common
    /// distribution files. Arial, Times New Roman, and Courier New get faces
    /// of their own only when fontconfig resolves them to that font or to a
    /// metric-compatible replacement (Liberation, Croscore), the aliases
    /// pages written for those fonts are laid out for; otherwise they fall
    /// back to their generic family like any uninstalled font would.
    pub fn page_font_faces() -> Vec<browser_shell::PageFontFace> {
        // (family, fallback file stems by distribution, before the style suffix).
        const GENERICS: [(&str, &[&str]); 3] = [
            (
                "sans-serif",
                &[
                    "google-noto/NotoSans",
                    "noto/NotoSans",
                    "truetype/noto/NotoSans",
                    "truetype/dejavu/DejaVuSans",
                    "dejavu-sans-fonts/DejaVuSans",
                    "TTF/DejaVuSans",
                ],
            ),
            (
                "serif",
                &[
                    "google-noto/NotoSerif",
                    "noto/NotoSerif",
                    "truetype/noto/NotoSerif",
                    "truetype/dejavu/DejaVuSerif",
                    "dejavu-serif-fonts/DejaVuSerif",
                    "TTF/DejaVuSerif",
                ],
            ),
            (
                "monospace",
                &[
                    "google-noto/NotoSansMono",
                    "noto/NotoSansMono",
                    "truetype/noto/NotoSansMono",
                    "truetype/dejavu/DejaVuSansMono",
                    "dejavu-sans-mono-fonts/DejaVuSansMono",
                    "TTF/DejaVuSansMono",
                ],
            ),
        ];
        // (family, the families fontconfig may resolve it to).
        const CORE_FONTS: [(&str, &[&str]); 3] = [
            ("Arial", &["Arial", "Liberation Sans", "Arimo"]),
            (
                "Times New Roman",
                &["Times New Roman", "Liberation Serif", "Tinos"],
            ),
            (
                "Courier New",
                &["Courier New", "Liberation Mono", "Cousine"],
            ),
        ];
        // (bold, italic, fontconfig style, Noto suffix, DejaVu suffix).
        const STYLES: [(bool, bool, &str, &str, &str); 4] = [
            (false, false, "regular", "-Regular", ""),
            (true, false, "bold", "-Bold", "-Bold"),
            (false, true, "italic", "-Italic", "-Oblique"),
            (true, true, "bold:italic", "-BoldItalic", "-BoldOblique"),
        ];
        let mut faces = Vec::new();
        for (bold, italic, style, noto, dejavu) in STYLES {
            for (family, stems) in GENERICS {
                let mut files: Vec<PathBuf> = fontconfig_match(&format!("{family}:{style}"))
                    .into_iter()
                    .collect();
                files.extend(stems.iter().map(|stem| {
                    let suffix = if stem.contains("Noto") { noto } else { dejavu };
                    PathBuf::from(format!("/usr/share/fonts/{stem}{suffix}.ttf"))
                }));
                faces.push(browser_shell::PageFontFace::new(
                    family, bold, italic, files,
                ));
            }
            for (family, accepted) in CORE_FONTS {
                if let Some(file) = fontconfig_family_match(&format!("{family}:{style}"), accepted)
                {
                    faces.push(browser_shell::PageFontFace::new(
                        family,
                        bold,
                        italic,
                        vec![file],
                    ));
                }
            }
        }
        faces
    }

    /// Asks fontconfig for `pattern` and returns the matched file only when
    /// the matched family is one of `accepted`, so a font that is merely the
    /// desktop's fallback does not pose as the requested one.
    fn fontconfig_family_match(pattern: &str, accepted: &[&str]) -> Option<PathBuf> {
        let output = Command::new("fc-match")
            .args(["--format=%{family[0]}\n%{file}", pattern])
            .output()
            .ok()
            .filter(|output| output.status.success())?;
        let text = String::from_utf8(output.stdout).ok()?;
        let (family, file) = text.split_once('\n')?;
        let family = family.trim();
        if !accepted
            .iter()
            .any(|name| name.eq_ignore_ascii_case(family))
        {
            log::debug!("fontconfig has no {pattern} face (matched {family:?})");
            return None;
        }
        log::debug!("fontconfig {pattern} font: {family} at {}", file.trim());
        Some(PathBuf::from(file.trim()))
    }

    /// Asks fontconfig for the file backing the user's default font for
    /// `pattern`, such as `serif` or `sans-serif`. Returns `None` when
    /// `fc-match` is unavailable or fails, so the fallback lists still apply.
    fn fontconfig_match(pattern: &str) -> Option<PathBuf> {
        let output = match Command::new("fc-match")
            .args(["--format=%{file}", pattern])
            .output()
        {
            Ok(output) => output,
            Err(error) => {
                log::debug!("fc-match unavailable for {pattern}: {error}; using fallback fonts");
                return None;
            }
        };
        if !output.status.success() {
            log::debug!(
                "fc-match {pattern} failed with {}; using fallback fonts",
                output.status
            );
            return None;
        }
        let path = String::from_utf8(output.stdout).ok()?;
        let path = path.trim();
        if path.is_empty() {
            log::debug!("fc-match {pattern} returned no file; using fallback fonts");
            return None;
        }
        log::debug!("fontconfig {pattern} font: {path}");
        Some(PathBuf::from(path))
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("browser-linux requires Linux.");
}
