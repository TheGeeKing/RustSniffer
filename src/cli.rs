//! Command line, in the style of `scan C:\ filter *.jpg export "CSV" out.csv`.

#[cfg(windows)]
use windows::Win32::System::Environment::GetCommandLineW;

#[cfg(windows)]
macro_rules! examples {
    () => {
        r#"    rustsniffer C:\Windows
    rustsniffer scan C:\ filter *.jpg;*.gif
    rustsniffer scan C:\ filter *.jpg scan D:\;E:\ filter *.gif;>100kb
    rustsniffer scan C:\ export "Grouped by folder" C:\report.txt autoclose"#
    };
}

// Most shells give `;`, `*` and `>` a meaning of their own.
#[cfg(not(windows))]
macro_rules! examples {
    () => {
        r#"    rustsniffer /usr
    rustsniffer scan / filter "*.jpg;*.gif"
    rustsniffer scan / filter "*.jpg" scan "/home;/mnt" filter "*.gif;>100kb"
    rustsniffer scan / export "Grouped by folder" report.txt autoclose"#
    };
}

pub const HELP: &str = concat!(
    r#"scan "<path>"
    Opens a view on a folder. Separate several paths with ;
load "<file>"
    Opens a snapshot, or a list written by du. Separate several files with ;
filter "<filter>"
    Applies a filter to the scan or load before it
export "<name>" "<file>"
    Writes a report with the named export configuration at the end of the scan
save "<file>"
    Saves a snapshot at the end of the scan
autoclose
    Closes the program once all exports are done
help
    Shows this list

Examples
"#,
    examples!()
);

#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    Folder(String),
    Snapshot(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Output {
    /// Export configuration, or `None` for a snapshot.
    pub template: Option<String>,
    pub file: String,
}

/// A view to open, with what to do in it.
#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub source: Source,
    pub filter: String,
    pub outputs: Vec<Output>,
}

impl Request {
    pub fn new(source: Source) -> Self {
        Self { source, filter: String::new(), outputs: Vec::new() }
    }
}

#[derive(Debug, Default, PartialEq)]
pub struct Commands {
    pub requests: Vec<Request>,
    pub autoclose: bool,
    pub help: bool,
}

/// The arguments of this program.
#[cfg(not(windows))]
pub fn arguments() -> Vec<String> {
    std::env::args_os().skip(1).map(|text| text.to_string_lossy().into_owned()).collect()
}

/// The arguments of this program.
#[cfg(windows)]
pub fn arguments() -> Vec<String> {
    // SAFETY: the returned string is NUL-terminated and lives as long as the process.
    let line = unsafe { GetCommandLineW().to_string() };
    split_arguments(&line.unwrap_or_default()).into_iter().skip(1).collect()
}

/// Splits a command line at spaces outside quotes. Unlike the usual rules, a
/// backslash never escapes a quote, so that `"C:\"` is a drive.
#[cfg(windows)]
fn split_arguments(line: &str) -> Vec<String> {
    let mut arguments = Vec::new();
    let mut current: Option<String> = None;
    let mut quoted = false;
    for c in line.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                current.get_or_insert_default();
            }
            ' ' | '\t' if !quoted => arguments.extend(current.take()),
            _ => current.get_or_insert_default().push(c),
        }
    }
    arguments.extend(current);
    arguments
}

/// Splits `C:\;"D:\some folder"` into its paths.
pub fn split_paths(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(';').map(|p| p.trim().trim_matches('"').to_owned()).filter(|p| !p.is_empty())
}

pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Commands, String> {
    let mut args = args.into_iter();
    let mut commands = Commands::default();
    // Requests opened by the last scan or load command.
    let mut current = 0;
    while let Some(word) = args.next() {
        let mut value = |what: &str| args.next().ok_or(format!("{word} needs {what}"));
        match word.to_lowercase().as_str() {
            "help" | "--help" | "-h" | "/?" => commands.help = true,
            "autoclose" => commands.autoclose = true,
            kind @ ("scan" | "load") => {
                let value = value("a path")?;
                current = commands.requests.len();
                let source = if kind == "scan" { Source::Folder } else { Source::Snapshot };
                commands.requests.extend(split_paths(&value).map(|p| Request::new(source(p))));
            }
            kind @ ("filter" | "export" | "save") => {
                let output = match kind {
                    "filter" => {
                        let filter = value("a filter")?;
                        commands.requests[current..]
                            .iter_mut()
                            .for_each(|r| r.filter = filter.clone());
                        None
                    }
                    "export" => {
                        Some(Output { template: Some(value("a name")?), file: value("a file")? })
                    }
                    _ => Some(Output { template: None, file: value("a file")? }),
                };
                if commands.requests.is_empty() {
                    return Err(format!("{kind} must come after scan or load"));
                }
                if let Some(output) = output {
                    commands.requests[current..]
                        .iter_mut()
                        .for_each(|r| r.outputs.push(output.clone()));
                }
            }
            // A bare path, which is also what dropping a folder on the program gives.
            _ if std::path::Path::new(&word).exists() => {
                current = commands.requests.len();
                let folder = std::path::Path::new(&word).is_dir();
                let source = if folder { Source::Folder } else { Source::Snapshot };
                commands.requests.push(Request::new(source(word)));
            }
            _ => return Err(format!("Unknown command or missing path: {word}")),
        }
    }
    Ok(commands)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(args: &[&str]) -> Result<Commands, String> {
        parse(args.iter().map(|a| a.to_string()))
    }

    #[test]
    fn commands_apply_to_the_scan_before_them() {
        let commands = run(&[
            "scan",
            r"c:\",
            "filter",
            "*.jpg",
            "scan",
            r"d:\;e:\",
            "filter",
            ">1kb",
            "export",
            "CSV",
            "out.csv",
            "autoclose",
        ])
        .unwrap();
        assert!(commands.autoclose);
        let output = Output { template: Some("CSV".into()), file: "out.csv".into() };
        let request = |path: &str, filter: &str, outputs| Request {
            source: Source::Folder(path.into()),
            filter: filter.into(),
            outputs,
        };
        assert_eq!(
            commands.requests,
            [
                request(r"c:\", "*.jpg", vec![]),
                request(r"d:\", ">1kb", vec![output.clone()]),
                request(r"e:\", ">1kb", vec![output]),
            ]
        );
    }

    #[cfg(windows)]
    #[test]
    fn quoted_drives_keep_their_backslash() {
        let line = r#""C:\my apps\rustsniffer.exe" scan "C:\;D:\"  filter "a b;>1mb" save "" "#;
        let expected =
            [r"C:\my apps\rustsniffer.exe", "scan", r"C:\;D:\", "filter", "a b;>1mb", "save", ""];
        assert_eq!(split_arguments(line), expected);
    }

    #[test]
    fn accepts_bare_paths_and_reports_mistakes() {
        let folder = if cfg!(windows) { r"C:\Windows" } else { "/usr" };
        let commands = run(&[folder]).unwrap();
        assert_eq!(commands.requests[0].source, Source::Folder(folder.into()));
        assert!(run(&["scan"]).is_err());
        assert!(run(&["filter", "*.jpg"]).is_err());
        assert!(run(&["whatever"]).is_err());
        assert!(run(&["help"]).unwrap().help);
    }
}
