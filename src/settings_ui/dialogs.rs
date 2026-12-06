//! Native file dialogs for the settings window.
//!
//! A dialog blocks until the user answers, so it runs on its own thread and
//! reports back through a channel; the UI keeps painting meanwhile. (On macOS
//! rfd forwards the dialog itself to the main thread, as AppKit requires.)
//! Picked files are also checked on that thread, since fonts and images can be
//! large.

use crossbeam_channel::{bounded, Receiver, TryRecvError};
use std::path::{Path, PathBuf};

/// What a dialog was opened for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Purpose {
    /// Pick a TTF/OTF file for the terminal and editor.
    MonoFont,
    /// Pick the theme's background image.
    BackgroundImage,
    /// Pick a theme file to import.
    ImportTheme,
    /// Choose where to export the named theme to.
    ExportTheme { name: String },
}

/// How a dialog ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Cancelled,
    Picked(PathBuf),
    /// A file was picked but cannot be used; the message says why.
    Rejected(String),
}

/// A dialog that is open (or about to open) on its own thread.
pub struct PendingDialog {
    purpose: Purpose,
    result: Receiver<Outcome>,
}

impl PendingDialog {
    /// Show the dialog for `purpose`. `start_dir` is where it opens, if known.
    pub fn open(purpose: Purpose, start_dir: Option<PathBuf>, ctx: &egui::Context) -> std::io::Result<Self> {
        let (tx, result) = bounded(1);
        let ctx = ctx.clone();
        let job = purpose.clone();
        std::thread::Builder::new().name("file-dialog".into()).spawn(move || {
            let _ = tx.send(run(&job, start_dir.as_deref()));
            ctx.request_repaint();
        })?;
        Ok(Self { purpose, result })
    }

    /// The outcome once the user has answered, with what the dialog was for.
    /// `None` while the dialog is still open.
    pub fn poll(&self) -> Option<(Purpose, Outcome)> {
        match self.result.try_recv() {
            Ok(outcome) => Some((self.purpose.clone(), outcome)),
            Err(TryRecvError::Empty) => None,
            // The dialog thread died without answering: same as cancelling.
            Err(TryRecvError::Disconnected) => Some((self.purpose.clone(), Outcome::Cancelled)),
        }
    }
}

fn run(purpose: &Purpose, start_dir: Option<&Path>) -> Outcome {
    let mut dialog = rfd::FileDialog::new();
    if let Some(dir) = start_dir.filter(|d| d.is_dir()) {
        dialog = dialog.set_directory(dir);
    }
    let picked = match purpose {
        Purpose::MonoFont => dialog
            .set_title("Choose a monospace font")
            .add_filter("Fonts", &["ttf", "otf", "ttc"])
            .pick_file(),
        Purpose::BackgroundImage => dialog
            .set_title("Choose a background image")
            .add_filter("Images", &["png", "jpg", "jpeg", "webp", "gif", "bmp"])
            .pick_file(),
        Purpose::ImportTheme => {
            dialog.set_title("Import theme").add_filter("Theme", &["toml"]).pick_file()
        }
        Purpose::ExportTheme { name } => dialog
            .set_title("Export theme")
            .add_filter("Theme", &["toml"])
            .set_file_name(format!("{}.toml", super::store::file_stem_for(name)))
            .save_file(),
    };
    let Some(path) = picked else { return Outcome::Cancelled };
    let check = match purpose {
        Purpose::MonoFont => check_font(&path),
        Purpose::BackgroundImage => check_image(&path),
        Purpose::ImportTheme | Purpose::ExportTheme { .. } => Ok(()),
    };
    match check {
        Ok(()) => Outcome::Picked(path),
        Err(why) => Outcome::Rejected(why),
    }
}

fn display_name(path: &Path) -> String {
    path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned()
}

/// Can egui load this font? It must be checked up front: installing font data
/// that does not parse makes egui panic.
pub fn check_font(path: &Path) -> Result<(), String> {
    let name = display_name(path);
    let bytes = std::fs::read(path).map_err(|e| format!("Cannot read {name}: {e}"))?;
    check_font_bytes(&bytes).map_err(|why| format!("{name} is not a usable font: {why}"))
}

fn check_font_bytes(bytes: &[u8]) -> Result<(), String> {
    use skrifa::MetadataProvider as _;
    let font = skrifa::FontRef::from_index(bytes, 0).map_err(|e| e.to_string())?;
    // A file can have a valid table directory and still contain no glyphs.
    if font.charmap().mappings().next().is_none() {
        return Err("it maps no characters".to_string());
    }
    Ok(())
}

/// Is this an image the app can show? Only the header is read. Like the
/// app's loader, the format is taken from the file extension.
pub fn check_image(path: &Path) -> Result<(), String> {
    let name = display_name(path);
    image::ImageReader::open(path)
        .map_err(|e| format!("Cannot read {name}: {e}"))?
        .into_dimensions()
        .map(|_| ())
        .map_err(|e| format!("{name} is not a supported image: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn font_bytes(data: &egui::FontData) -> &[u8] {
        (*data.font).as_ref()
    }

    #[test]
    fn bundled_fonts_pass_the_font_check() {
        let fonts = egui::FontDefinitions::default();
        assert!(!fonts.font_data.is_empty());
        for (name, data) in &fonts.font_data {
            assert_eq!(check_font_bytes(font_bytes(data)), Ok(()), "{name}");
        }
    }

    #[test]
    fn non_fonts_are_rejected_with_a_message() {
        assert!(check_font_bytes(b"").is_err());
        assert!(check_font_bytes(b"definitely not a font").is_err());
        assert!(check_font_bytes(&[0u8; 4096]).is_err());
        // A real font cut short.
        let fonts = egui::FontDefinitions::default();
        let data = fonts.font_data.values().next().unwrap();
        assert!(check_font_bytes(&font_bytes(data)[..64]).is_err());

        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("fake.ttf");
        std::fs::write(&fake, "<html>").unwrap();
        let err = check_font(&fake).unwrap_err();
        assert!(err.contains("fake.ttf") && err.contains("not a usable font"), "{err}");
        let err = check_font(&dir.path().join("missing.ttf")).unwrap_err();
        assert!(err.contains("Cannot read missing.ttf"), "{err}");
    }

    #[test]
    fn font_files_on_disk_pass() {
        let fonts = egui::FontDefinitions::default();
        let data = fonts.font_data.values().next().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Ünï cödé.ttf");
        std::fs::write(&path, font_bytes(data)).unwrap();
        assert_eq!(check_font(&path), Ok(()));
    }

    #[test]
    fn image_check_reads_real_images_only() {
        let dir = tempfile::tempdir().unwrap();
        let png = dir.path().join("pixel.png");
        image::RgbaImage::from_pixel(2, 3, image::Rgba([1, 2, 3, 255])).save(&png).unwrap();
        assert_eq!(check_image(&png), Ok(()));

        // The app decodes by extension, so a mislabeled file is rejected up front.
        let renamed = dir.path().join("pixel.jpg");
        std::fs::copy(&png, &renamed).unwrap();
        assert!(check_image(&renamed).is_err());
        let no_extension = dir.path().join("pixel");
        std::fs::copy(&png, &no_extension).unwrap();
        assert!(check_image(&no_extension).is_err());

        let fake = dir.path().join("fake.png");
        std::fs::write(&fake, "not an image").unwrap();
        let err = check_image(&fake).unwrap_err();
        assert!(err.contains("fake.png"), "{err}");
        assert!(check_image(&dir.path().join("missing.png")).is_err());
        assert!(check_image(dir.path()).is_err());
    }

    #[test]
    fn export_suggests_a_portable_file_name() {
        assert_eq!(format!("{}.toml", super::super::store::file_stem_for("Rosé Pine (custom)")), "rosé-pine-custom.toml");
    }
}
