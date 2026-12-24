//! Replaces the program with a newer release from GitHub.
//!
//! A release is downloaded and unpacked into a folder next to the program, so
//! that putting it in place only takes two renames. Until then, the running
//! program is left alone.

use std::fs::{self, File, TryLockError};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use std::{fmt, io, process, thread};

use aws_lc_rs::signature::{ED25519, UnparsedPublicKey};
use sha2::{Digest, Sha256};
use ureq::Agent;
use ureq::config::Config;
use ureq::tls::{RootCerts, TlsConfig};

use crate::config::program;

const RELEASES: &str = "https://github.com/TheGeeKing/RustSniffer/releases";
/// Set when the release workflow builds the program, to the name that its files
/// have there. Programs built from source do not replace themselves.
const PLATFORM: Option<&str> = option_env!("RUSTSNIFFER_PLATFORM");
/// Belongs to the private key that signs the releases. Programs that are already
/// installed only accept releases signed with it.
const PUBLIC_KEY: &[u8] = include_bytes!("../packaging/update-key.der");
const SUMS: &str = "SHA256SUMS";
const ARCHIVE: &str = if cfg!(target_os = "linux") { "tar.gz" } else { "zip" };
/// What the archives contain, apart from the read me.
const CONTENT: &str = if cfg!(windows) {
    "rustsniffer.exe"
} else if cfg!(target_os = "macos") {
    "RustSniffer.app"
} else {
    "rustsniffer"
};
const FOLDER: &str = ".rustsniffer-update";
const LOCK: &str = "lock";
/// Many times the size of a release.
const MAX_BYTES: u64 = 200 << 20;
const CHECK_TIMEOUT: Duration = Duration::from_secs(20);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(15 * 60);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version([u32; 3]);

impl Version {
    /// Version of this program.
    pub fn current() -> Self {
        Self::parse(env!("CARGO_PKG_VERSION")).unwrap_or(Self([0; 3]))
    }

    /// Accepts three numbers and nothing else, as this ends up in addresses and
    /// names of files.
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = text.split('.').map(|part| {
            let is_number = part.bytes().all(|b| b.is_ascii_digit());
            part.parse().ok().filter(|_| is_number)
        });
        let version = [parts.next()??, parts.next()??, parts.next()??];
        parts.next().is_none().then_some(Self(version))
    }

    /// Web page about this release.
    pub fn page(self) -> String {
        format!("{RELEASES}/tag/v{self}")
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [major, minor, patch] = self.0;
        write!(f, "{major}.{minor}.{patch}")
    }
}

/// Whether this build can replace itself.
pub fn is_supported() -> bool {
    PLATFORM.is_some() && target().is_some()
}

/// What an update replaces: the program, or the whole bundle on macOS.
fn target() -> Option<PathBuf> {
    let program = program()?;
    if cfg!(target_os = "macos") {
        let bundle = program.ancestors().nth(3)?;
        bundle.extension().is_some_and(|e| e == "app").then(|| bundle.to_owned())
    } else {
        Some(program.to_owned())
    }
}

/// Looks for a release newer than this program.
pub fn check() -> Result<Option<Version>, String> {
    // Leads to the page of the latest release. Unlike the API of GitHub, this
    // has no limit that everyone behind the same address shares.
    let response = agent(CHECK_TIMEOUT, 0)
        .head(format!("{RELEASES}/latest"))
        .call()
        .map_err(|e| format!("Cannot reach GitHub: {e}"))?;
    let page = response.headers().get("location").and_then(|value| value.to_str().ok());
    let latest = page.and_then(version_of_page).ok_or("GitHub did not name the latest release")?;
    Ok((latest > Version::current()).then_some(latest))
}

fn version_of_page(url: &str) -> Option<Version> {
    Version::parse(url.rsplit_once("/tag/v")?.1)
}

/// Downloads a release and unpacks it next to the program.
pub fn download(version: Version) -> Result<Staged, String> {
    let platform = PLATFORM.ok_or("This program was built from source")?;
    let target = target().ok_or("The program is not in an app bundle")?;
    let folder = match Folder::open(&target) {
        Ok(Some(folder)) => folder,
        Ok(None) => return Err("Another open copy of the program is updating it".into()),
        Err(e) => return Err(format!("Cannot write to the folder of the program: {e}")),
    };
    let name = format!("RustSniffer-{version}-{platform}");
    let archive = format!("{name}.{ARCHIVE}");
    let agent = agent(DOWNLOAD_TIMEOUT, 10);
    let get = |file: &str| -> Result<Vec<u8>, String> {
        let url = format!("{RELEASES}/download/v{version}/{file}");
        let response = agent.get(url).call();
        response
            .and_then(|r| r.into_body().into_with_config().limit(MAX_BYTES).read_to_vec())
            .map_err(|e| format!("Cannot download {file}: {e}"))
    };
    let sums = get(SUMS)?;
    // The names in the list contain the version, so the list of another release
    // is of no use here.
    if !is_signed(&sums, &get(&format!("{SUMS}.sig"))?, PUBLIC_KEY) {
        return Err(format!("{SUMS} is not signed by the author of the program"));
    }
    let bytes = get(&archive)?;
    if !is_intact(&bytes, &archive, &String::from_utf8_lossy(&sums)) {
        return Err(format!("{archive} does not match its checksum"));
    }
    unpack(&bytes, &name, &folder)
        .and_then(|()| Staged::new(version, target, folder))
        .map_err(|e| format!("Cannot unpack {archive}: {e}"))
}

fn agent(timeout: Duration, redirects: u32) -> Agent {
    // Trusts what the system trusts, which can include a company's own proxy.
    let tls = TlsConfig::builder().root_certs(RootCerts::PlatformVerifier).build();
    Config::builder()
        .https_only(true)
        .tls_config(tls)
        .user_agent(concat!("RustSniffer/", env!("CARGO_PKG_VERSION")))
        .timeout_global(Some(timeout))
        .max_redirects(redirects)
        .build()
        .new_agent()
}

/// Whether the signature was made with the private key of `public_key`.
fn is_signed(bytes: &[u8], signature: &[u8], public_key: &[u8]) -> bool {
    UnparsedPublicKey::new(&ED25519, public_key).verify(bytes, signature).is_ok()
}

/// Compares a file with its line in a list written by `sha256sum`.
fn is_intact(bytes: &[u8], name: &str, sums: &str) -> bool {
    let mut lines = sums.lines().filter_map(|line| line.split_once(char::is_whitespace));
    // Binary mode puts a star in front of the name.
    let expected = lines.find(|(_, file)| file.trim_start().trim_start_matches('*') == name);
    let actual: String = Sha256::digest(bytes).iter().map(|byte| format!("{byte:02x}")).collect();
    expected.is_some_and(|(sum, _)| sum.eq_ignore_ascii_case(&actual))
}

/// Writes the program from the archive to `folder.staged()`.
#[cfg(windows)]
fn unpack(bytes: &[u8], name: &str, folder: &Folder) -> io::Result<()> {
    let mut archive = zip::ZipArchive::new(io::Cursor::new(bytes))?;
    let mut program = archive.by_name(&format!("{name}/{CONTENT}"))?;
    let mut file = File::create_new(folder.staged())?;
    io::copy(&mut program, &mut file)?;
    file.sync_all()
}

/// Writes the program from the archive to `folder.staged()`.
#[cfg(target_os = "linux")]
fn unpack(bytes: &[u8], name: &str, folder: &Folder) -> io::Result<()> {
    let wanted = Path::new(name).join(CONTENT);
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(bytes));
    for entry in archive.entries()? {
        let mut entry = entry?;
        if entry.header().entry_type().is_file() && *entry.path()? == wanted {
            let mut file = File::create_new(folder.staged())?;
            io::copy(&mut entry, &mut file)?;
            return file.sync_all();
        }
    }
    Err(io::Error::from(io::ErrorKind::NotFound))
}

/// Writes the bundle from the archive to `folder.staged()`.
#[cfg(target_os = "macos")]
fn unpack(bytes: &[u8], _: &str, folder: &Folder) -> io::Result<()> {
    let archive = folder.path.join("archive.zip");
    let unpacked = folder.path.join("unpacked");
    fs::write(&archive, bytes)?;
    // Keeps the signature and permissions, and is what packed it.
    let mut ditto = Command::new("/usr/bin/ditto");
    let output = ditto.args(["-x", "-k"]).args([&archive, &unpacked]).output()?;
    if !output.status.success() {
        return Err(io::Error::other(String::from_utf8_lossy(&output.stderr).trim().to_owned()));
    }
    fs::rename(unpacked.join(CONTENT), folder.staged())
}

/// Removes what an earlier update left behind. On Windows, that is always the
/// old program, which cannot be deleted while it runs.
pub fn clean_up() {
    let Some(target) = target().filter(|_| PLATFORM.is_some()) else {
        return;
    };
    // After a restart, the old program may take a moment to end.
    for _ in 0..10 {
        if !target.with_file_name(FOLDER).exists() {
            return;
        }
        match Folder::open(&target) {
            Ok(Some(folder)) => drop(folder),
            // In use by another copy of the program, or not ours to change.
            _ => return,
        }
        thread::sleep(Duration::from_millis(300));
    }
}

/// Folder for the files of one update, next to the program. Its lock keeps
/// other copies of the program out. Deleted as far as possible when dropped.
struct Folder {
    path: PathBuf,
    /// Closing it gives up the lock.
    _lock: File,
}

impl Folder {
    /// Gives an empty folder, or `None` if another copy of the program uses it.
    fn open(target: &Path) -> io::Result<Option<Self>> {
        let path = target.with_file_name(FOLDER);
        match fs::create_dir(&path) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
            _ => {}
        }
        let lock = File::create(path.join(LOCK))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(TryLockError::Error(e)) => return Err(e),
        }
        let folder = Self { path, _lock: lock };
        folder.clear();
        Ok(Some(folder))
    }

    /// Deletes everything but the lock and programs that still run.
    fn clear(&self) {
        for entry in fs::read_dir(&self.path).into_iter().flatten().flatten() {
            if entry.file_name() == LOCK {
                continue;
            }
            let path = entry.path();
            let _ = match entry.file_type() {
                Ok(kind) if kind.is_dir() => fs::remove_dir_all(path),
                _ => fs::remove_file(path),
            };
        }
    }

    fn staged(&self) -> PathBuf {
        self.path.join("new")
    }

    /// Where the replaced program goes. Another one may still run there.
    fn old(&self) -> PathBuf {
        let free = |i: &u32| !self.path.join(format!("old-{i}")).exists();
        self.path.join(format!("old-{}", (0..).find(free).unwrap_or(process::id())))
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        self.clear();
        // Fails if something is left, which the next update deletes.
        let _ = fs::remove_file(self.path.join(LOCK));
        let _ = fs::remove_dir(&self.path);
    }
}

/// A release that is ready to be put in place. Dropping it calls that off.
pub struct Staged {
    pub version: Version,
    target: PathBuf,
    folder: Folder,
}

impl Staged {
    fn new(version: Version, target: PathBuf, folder: Folder) -> io::Result<Self> {
        if cfg!(not(target_os = "macos")) {
            // Of the user's choice, such as who may run it.
            fs::set_permissions(folder.staged(), fs::metadata(&target)?.permissions())?;
        }
        Ok(Self { version, target, folder })
    }

    /// Replaces the program. The running one goes on as before.
    pub fn install(&self) -> io::Result<()> {
        let old = self.folder.old();
        fs::rename(&self.target, &old)?;
        fs::rename(self.folder.staged(), &self.target).inspect_err(|_| {
            let _ = fs::rename(&old, &self.target);
        })
    }
}

/// Starts the program again, after an update.
pub fn restart() -> io::Result<()> {
    let target = target().ok_or(io::ErrorKind::NotFound)?;
    let mut command = if cfg!(target_os = "macos") {
        let mut open = Command::new("/usr/bin/open");
        open.arg("-n").arg(target);
        open
    } else {
        Command::new(target)
    };
    command.spawn().map(drop)
}

#[cfg(test)]
mod tests {
    use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair};

    use super::*;

    /// Folder with a program in it, deleted at the end of a test.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let name = format!("rustsniffer-update-{name}-{}", process::id());
            let path = std::env::temp_dir().join(name);
            fs::create_dir_all(&path).unwrap();
            fs::write(path.join("program"), "old").unwrap();
            Self(path)
        }

        fn program(&self) -> PathBuf {
            self.0.join("program")
        }

        fn stage(&self) -> Staged {
            let folder = Folder::open(&self.program()).unwrap().expect("the folder is free");
            fs::write(folder.staged(), "new").unwrap();
            Staged::new(Version([9, 0, 0]), self.program(), folder).unwrap()
        }

        fn files(&self) -> usize {
            fs::read_dir(&self.0).unwrap().count()
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn versions_compare_as_numbers() {
        let parse = |text| Version::parse(text);
        assert!(parse("1.10.0") > parse("1.9.12"));
        assert_eq!(parse("1.2.3").unwrap().to_string(), "1.2.3");
        for wrong in ["", "1.2", "1.2.3.4", "1.2.3-beta", "1.+2.3", "1..3", "../../x"] {
            assert_eq!(parse(wrong), None, "{wrong}");
        }
        assert_ne!(Version::current(), Version([0; 3]));
        let page = Version([1, 2, 3]).page();
        assert_eq!(version_of_page(&page), Some(Version([1, 2, 3])));
        assert_eq!(version_of_page(RELEASES), None);
    }

    #[test]
    fn only_the_listed_file_is_intact() {
        let sum = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let sums = format!("{}  b.zip\n{sum}  a.zip\n{sum} *c.zip\n", "0".repeat(64));
        assert!(is_intact(b"abc", "a.zip", &sums));
        assert!(is_intact(b"abc", "c.zip", &sums));
        assert!(!is_intact(b"abd", "a.zip", &sums));
        assert!(!is_intact(b"abc", "b.zip", &sums));
        assert!(!is_intact(b"abc", "zip", &sums));
        assert!(!is_intact(b"abc", "a.zip", ""));
    }

    #[test]
    fn only_the_right_key_signs() {
        let [ours, other] = [(); 2].map(|()| Ed25519KeyPair::generate().unwrap());
        let public_key = ours.public_key().as_ref();
        let signature = ours.sign(b"sums");
        assert!(is_signed(b"sums", signature.as_ref(), public_key));
        assert!(!is_signed(b"other", signature.as_ref(), public_key));
        assert!(!is_signed(b"sums", other.sign(b"sums").as_ref(), public_key));
        assert!(!is_signed(b"sums", b"", public_key));
    }

    /// Made by the commands in the release workflow, with a key only used here.
    #[test]
    fn reads_keys_and_signatures_of_openssl() {
        let public_key = include_bytes!("../tests/signature/key.der");
        let signature = include_bytes!("../tests/signature/message.sig");
        assert!(is_signed(b"message", signature, public_key));
        // The real key has the same format, so it is a key at all.
        assert_eq!(PUBLIC_KEY.len(), public_key.len());
        assert_eq!(PUBLIC_KEY[..12], public_key[..12]);
    }

    #[test]
    fn install_replaces_the_program_and_cleans_up() {
        let dir = TempDir::new("install");
        let staged = dir.stage();
        assert_eq!(fs::read(dir.program()).unwrap(), b"old");
        staged.install().unwrap();
        assert_eq!(fs::read(dir.program()).unwrap(), b"new");
        drop(staged);
        assert_eq!(dir.files(), 1);
    }

    #[test]
    fn a_failed_install_keeps_the_program() {
        let dir = TempDir::new("failed");
        let staged = dir.stage();
        fs::remove_file(staged.folder.staged()).unwrap();
        assert!(staged.install().is_err());
        assert_eq!(fs::read(dir.program()).unwrap(), b"old");
    }

    #[test]
    fn one_copy_updates_at_a_time() {
        let dir = TempDir::new("lock");
        let staged = dir.stage();
        assert!(Folder::open(&dir.program()).unwrap().is_none());
        assert!(staged.folder.staged().exists());
        drop(staged);
        assert_eq!(dir.files(), 1);
        // Left behind by a program that was stopped.
        fs::create_dir(dir.0.join(FOLDER)).unwrap();
        fs::write(dir.0.join(FOLDER).join("new"), "half").unwrap();
        dir.stage().install().unwrap();
        assert_eq!(fs::read(dir.program()).unwrap(), b"new");
    }

    /// Packs a folder with the tool that the release workflow uses, or one
    /// that writes the same format.
    #[test]
    fn unpacks_release_archives() {
        let dir = TempDir::new("unpack");
        let name = "RustSniffer-9.0.0-test";
        let root = if cfg!(target_os = "macos") { CONTENT } else { name };
        let program = if cfg!(target_os = "macos") { "program" } else { CONTENT };
        fs::create_dir(dir.0.join(root)).unwrap();
        fs::write(dir.0.join(root).join("README.md"), "read me").unwrap();
        fs::write(dir.0.join(root).join(program), "new").unwrap();
        let archive = dir.0.join(format!("a.{ARCHIVE}"));
        let mut pack = if cfg!(windows) {
            let tar = Path::new(&std::env::var_os("SystemRoot").unwrap()).join("System32/tar.exe");
            let mut tar = Command::new(tar);
            tar.args(["-a", "-cf"]).arg(&archive).arg(root);
            tar
        } else if cfg!(target_os = "macos") {
            let mut ditto = Command::new("/usr/bin/ditto");
            ditto.args(["-c", "-k", "--keepParent", root]).arg(&archive);
            ditto
        } else {
            let mut tar = Command::new("tar");
            tar.arg("-czf").arg(&archive).arg(root);
            tar
        };
        assert!(pack.current_dir(&dir.0).status().unwrap().success());

        let folder = Folder::open(&dir.program()).unwrap().unwrap();
        let bytes = fs::read(&archive).unwrap();
        unpack(&bytes, name, &folder).unwrap();
        let unpacked = folder.staged();
        let unpacked = if unpacked.is_dir() { unpacked.join(program) } else { unpacked };
        assert_eq!(fs::read(unpacked).unwrap(), b"new");
        assert!(unpack(b"not an archive", name, &folder).is_err());
    }
}
