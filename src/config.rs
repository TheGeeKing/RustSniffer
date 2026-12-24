//! User settings, stored as a readable TOML file.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::{env, fmt, fs, io};

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

use crate::export::Template;
use crate::tree::SizeMode;

const FILE_NAME: &str = "rustsniffer.toml";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Color(pub [u8; 3]);

impl Serialize for Color {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let [r, g, b] = self.0;
        serializer.serialize_str(&format!("#{r:02x}{g:02x}{b:02x}"))
    }
}

impl<'de> Deserialize<'de> for Color {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        let digits = text.strip_prefix('#').filter(|d| d.len() == 6);
        let value = digits.and_then(|d| u32::from_str_radix(d, 16).ok());
        let [_, r, g, b] = value
            .ok_or_else(|| de::Error::custom(format!("{text:?} is not a color like #80c0ff")))?
            .to_be_bytes();
        Ok(Self([r, g, b]))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Style {
    Flat,
    Classes,
}

/// How a view shows its contents.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ViewKind {
    /// Nested boxes, like SpaceSniffer.
    Boxes,
    /// Folder tree and shaded map, like WinDirStat.
    Tree,
}

/// Arrangement of the tree view.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Panes {
    /// Tree and file types on top, map below.
    Classic,
    /// Tree beside the map, file types in a strip.
    Beside,
    /// Tree or file types in a sidebar.
    Sidebar,
}

/// What to do about new versions of the program.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Updates {
    /// Download them, and install them when the program closes.
    Install,
    /// Say that there is one.
    Ask,
    /// Do not look for them.
    Off,
}

/// Named group of file extensions with its own color.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FileClass {
    pub name: String,
    /// Separated by `;`, without dots.
    pub extensions: String,
    pub color: Color,
}

impl FileClass {
    pub fn extensions(&self) -> impl Iterator<Item = String> + '_ {
        self.extensions
            .split(';')
            .map(|e| e.trim().trim_start_matches(['*', '.']).to_lowercase())
            .filter(|e| !e.is_empty())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    // Geometry
    pub font_size: f32,
    /// Smallest element shown, in pixels per side.
    pub min_element: f32,
    /// Preferred width of an element relative to its height.
    pub proportion: f32,
    pub detail: u16,
    pub show_free: bool,
    pub show_unknown: bool,
    pub sort: bool,
    pub size_mode: SizeMode,
    pub view: ViewKind,
    pub panes: Panes,
    // Animation
    pub zoom_ms: u32,
    /// Keep rearranging the contents while zooming, instead of jumping there.
    pub animate_zoom: bool,
    pub scan_fps: u32,
    /// Redraw less often during a scan while the mouse is not used.
    pub adaptive_fps: bool,
    // Behavior
    pub scan_streams: bool,
    pub live_updates: bool,
    pub flash_when_done: bool,
    pub keep_tooltip: bool,
    pub tooltip_dates: bool,
    pub tooltip_ages: bool,
    pub popup_log: bool,
    pub log_warnings: bool,
    pub updates: Updates,
    // Look
    /// Names under the icons of the toolbar.
    pub toolbar_labels: bool,
    /// Shade the map of the tree view.
    pub cushions: bool,
    pub level_contrast: f32,
    pub border_contrast: f32,
    /// Number of parents highlighted along with the element under the mouse.
    pub halo_levels: u32,
    pub highlight_hover: bool,
    pub drop_shadow: bool,
    pub mouse_trail: bool,
    pub blink: bool,
    // Styles
    pub style: Style,
    pub drive_color: Color,
    pub folder_color: Color,
    pub file_color: Color,
    pub free_color: Color,
    pub unknown_color: Color,
    pub classes: Vec<FileClass>,
    pub templates: Vec<Template>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            font_size: 12.0,
            min_element: 4.0,
            proportion: 1.0,
            detail: 5,
            show_free: false,
            show_unknown: false,
            sort: true,
            size_mode: SizeMode::OnDisk,
            view: ViewKind::Boxes,
            panes: Panes::Beside,
            zoom_ms: 250,
            animate_zoom: true,
            scan_fps: 30,
            adaptive_fps: true,
            scan_streams: false,
            live_updates: true,
            flash_when_done: true,
            keep_tooltip: true,
            tooltip_dates: true,
            tooltip_ages: true,
            popup_log: false,
            log_warnings: true,
            updates: Updates::Install,
            toolbar_labels: true,
            cushions: false,
            level_contrast: 0.3,
            border_contrast: 0.5,
            halo_levels: 1,
            highlight_hover: true,
            drop_shadow: true,
            mouse_trail: false,
            blink: true,
            style: Style::Flat,
            drive_color: Color([0xd8, 0xa8, 0x68]),
            folder_color: Color([0xf0, 0xca, 0x92]),
            file_color: Color([0x80, 0xac, 0xd6]),
            free_color: Color([0x9c, 0xcc, 0x9c]),
            unknown_color: Color([0xb4, 0xb4, 0xb8]),
            classes: default_classes(),
            templates: Template::built_in(),
        }
    }
}

impl Config {
    /// Loads the settings. A missing file gives the defaults; a broken one
    /// gives the defaults and a message.
    pub fn load() -> (Self, Option<String>) {
        let path = path();
        match fs::read_to_string(&path) {
            Ok(text) => match toml::from_str(&text) {
                Ok(config) => (Self::checked(config), None),
                Err(e) => {
                    let message =
                        format!("Default settings used, {} is not valid: {e}", path.display());
                    (Self::default(), Some(message))
                }
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => (Self::default(), None),
            Err(e) => (Self::default(), Some(format!("Cannot read {}: {e}", path.display()))),
        }
    }

    /// Brings values edited by hand back into a usable range.
    fn checked(mut self) -> Self {
        self.font_size = self.font_size.clamp(6.0, 40.0);
        self.min_element = self.min_element.clamp(1.0, 100.0);
        self.proportion = self.proportion.clamp(0.2, 5.0);
        self.detail = self.detail.clamp(1, 50);
        self.scan_fps = self.scan_fps.clamp(1, 60);
        self.level_contrast = self.level_contrast.clamp(0.0, 1.0);
        self.border_contrast = self.border_contrast.clamp(0.0, 1.0);
        self
    }

    pub fn save(&self) -> Result<(), String> {
        let path = path();
        let save = || -> Result<(), Box<dyn std::error::Error>> {
            let text = toml::to_string_pretty(self)?;
            if let Some(dir) = path.parent() {
                fs::create_dir_all(dir)?;
            }
            fs::write(&path, text)?;
            Ok(())
        };
        save().map_err(|e| format!("Cannot save settings to {}: {e}", path.display()))
    }

    /// Maps each lowercase extension to the first class that lists it.
    pub fn class_index(&self) -> HashMap<String, usize> {
        let mut index = HashMap::new();
        for (i, class) in self.classes.iter().enumerate() {
            for extension in class.extensions() {
                index.entry(extension).or_insert(i);
            }
        }
        index
    }
}

/// Next to the program if a file is already there (portable use), otherwise in
/// the user's application data.
pub fn path() -> PathBuf {
    let portable = program().map(|program| program.with_file_name(FILE_NAME));
    match portable {
        Some(path) if path.exists() => path,
        _ => data_dir().unwrap_or_default().join("RustSniffer").join(FILE_NAME),
    }
}

/// The file of this program, where it was at the start. An update moves it, which
/// some systems notice.
pub fn program() -> Option<&'static Path> {
    static PROGRAM: LazyLock<Option<PathBuf>> = LazyLock::new(|| env::current_exe().ok());
    PROGRAM.as_deref()
}

/// Where programs keep their settings on this system.
fn data_dir() -> Option<PathBuf> {
    let variable = |name| env::var_os(name).filter(|value| !value.is_empty()).map(PathBuf::from);
    if cfg!(windows) {
        variable("APPDATA")
    } else if cfg!(target_os = "macos") {
        Some(variable("HOME")?.join("Library/Application Support"))
    } else {
        variable("XDG_CONFIG_HOME").or_else(|| Some(variable("HOME")?.join(".config")))
    }
}

/// Name without that of a stream. Elsewhere, a colon can be part of a name.
fn file_part(name: &str) -> &str {
    if cfg!(windows) { name.split(':').next().unwrap_or(name) } else { name }
}

/// Extension of a file name in lowercase. Streams use the one of their file.
pub fn extension(name: &str) -> Option<String> {
    let name = file_part(name);
    name.rsplit_once('.').map(|(_, e)| e.to_lowercase()).filter(|e| !e.is_empty())
}

/// Finds the class of a file. `buffer` is reused between calls, since this
/// runs for every file of a drive.
pub fn class_of(
    name: &str,
    classes: &HashMap<String, usize>,
    buffer: &mut String,
) -> Option<usize> {
    let name = file_part(name);
    let (_, extension) = name.rsplit_once('.')?;
    buffer.clear();
    if extension.is_ascii() {
        buffer.push_str(extension);
        buffer.make_ascii_lowercase();
    } else {
        buffer.extend(extension.chars().flat_map(char::to_lowercase));
    }
    classes.get(buffer.as_str()).copied()
}

impl fmt::Display for Style {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Flat => "Flat colors",
            Self::Classes => "File classes",
        })
    }
}

fn default_classes() -> Vec<FileClass> {
    [
        ("Archives", 0xd98c5f, "zip;7z;rar;gz;tgz;bz2;xz;zst;tar;cab;lz;lzma;lz4;arj;ace;jar;whl;nupkg;msix;appx"),
        ("Audio/Music", 0xb48ad6, "mp3;flac;wav;ogg;opus;m4a;aac;wma;aif;aiff;mid;mp2;ac3;amr;ape;alac;au;voc"),
        ("Video", 0xd66f8f, "mp4;mkv;avi;mov;wmv;webm;flv;mpg;mpeg;m4v;ts;m2ts;vob;3gp;ogv"),
        ("Images", 0x7cc47f, "jpg;jpeg;png;gif;bmp;tif;tiff;webp;heic;avif;raw;cr2;nef;arw;dng;svg;ico;psd;tga;dds;exr"),
        ("Documents", 0xe3d26f, "pdf;doc;docx;xls;xlsx;ppt;pptx;odt;ods;odp;rtf;txt;md;epub;mobi;csv;tex;djvu"),
        ("Programs", 0x6fa3dc, "exe;dll;sys;msi;msp;msu;ocx;scr;com;drv;cpl;so;dylib;bat;cmd;ps1"),
        ("Source code", 0x62bfc1, "rs;c;h;cpp;hpp;cc;cs;java;kt;py;js;ts;jsx;tsx;go;rb;php;swift;html;css;json;xml;yml;yaml;toml;sql;sh"),
        ("Build output", 0x9aa5b1, "o;obj;lib;a;pdb;ilk;rlib;rmeta;pch;class;pyc;map;node"),
        ("Disk images", 0xc9a27a, "iso;img;vhd;vhdx;vmdk;vdi;qcow2;wim;esd;dmg"),
        ("Data", 0x8fb573, "db;sqlite;sqlite3;mdb;accdb;pak;bin;dat;bundle;assets;parquet;gguf;safetensors;onnx;log;bak;tmp"),
    ]
    .into_iter()
    .map(|(name, color, extensions): (&str, u32, &str)| {
        let [_, r, g, b] = color.to_be_bytes();
        FileClass { name: name.into(), extensions: extensions.into(), color: Color([r, g, b]) }
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn survives_a_round_trip() {
        let config = Config::default();
        let text = toml::to_string_pretty(&config).unwrap();
        assert_eq!(toml::from_str::<Config>(&text).unwrap(), config);
    }

    #[test]
    fn missing_settings_use_defaults() {
        let config: Config = toml::from_str("detail = 9\nfile_color = \"#010203\"").unwrap();
        assert_eq!((config.detail, config.file_color), (9, Color([1, 2, 3])));
        assert_eq!(config.classes, Config::default().classes);
        assert!(toml::from_str::<Config>("file_color = \"red\"").is_err());
    }

    #[test]
    fn finds_extensions() {
        assert_eq!(extension("a.tar.GZ").as_deref(), Some("gz"));
        let with_colon = if cfg!(windows) { "txt" } else { "txt:zone" };
        assert_eq!(extension("a.txt:zone").as_deref(), Some(with_colon));
        assert_eq!(extension("Makefile"), None);
    }
}
