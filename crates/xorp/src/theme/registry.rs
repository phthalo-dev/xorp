//! The theme catalog: every theme found in Xorp's folder, Zed's user themes,
//! Zed's installed extensions and the built-ins.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use gpui::SharedString;

use super::resolve::{Appearance, builtin_family};
use super::schema::{ThemeContent, parse_family};

/// Where a theme came from, declared in precedence order (first wins).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ThemeSource {
    Xorp,
    ZedUser,
    ZedExtension,
    BuiltIn,
}

impl ThemeSource {
    pub fn label(self) -> &'static str {
        match self {
            Self::Xorp => "Xorp",
            Self::ZedUser | Self::ZedExtension => "Zed",
            Self::BuiltIn => "Built-in",
        }
    }
}

#[derive(Clone, Debug)]
pub struct ThemeDirs {
    pub xorp: PathBuf,
    pub zed_user: PathBuf,
    pub zed_extensions: PathBuf,
}

impl ThemeDirs {
    pub fn for_home(home: &Path) -> ThemeDirs {
        ThemeDirs {
            xorp: home.join("Library/Application Support/Xorp/themes"),
            zed_user: home.join(".config/zed/themes"),
            zed_extensions: home.join("Library/Application Support/Zed/extensions/installed"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct CatalogEntry {
    pub name: SharedString,
    pub appearance: Appearance,
    pub source: ThemeSource,
    /// `None` for built-ins.
    pub path: Option<PathBuf>,
    pub content: Arc<ThemeContent>,
}

#[derive(Clone, Default)]
pub struct Catalog {
    entries: Vec<CatalogEntry>,
}

impl Catalog {
    /// Sorted by name, case-insensitive.
    pub fn entries(&self) -> &[CatalogEntry] {
        &self.entries
    }

    /// Exact-name lookup.
    pub fn find(&self, name: &str) -> Option<&CatalogEntry> {
        self.entries.iter().find(|e| e.name.as_ref() == name)
    }
}

#[derive(Clone, Debug)]
pub struct LoadError {
    pub path: PathBuf,
    pub message: String,
}

fn json_files_in(dir: &Path) -> Vec<PathBuf> {
    let Ok(read) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = read
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json") && p.is_file())
        .collect();
    files.sort();
    files
}

/// Candidate files per source, each list sorted by path.
fn candidates(dirs: &ThemeDirs) -> Vec<(ThemeSource, PathBuf)> {
    let mut out = Vec::new();
    for p in json_files_in(&dirs.xorp) {
        out.push((ThemeSource::Xorp, p));
    }
    for p in json_files_in(&dirs.zed_user) {
        out.push((ThemeSource::ZedUser, p));
    }
    let mut exts: Vec<PathBuf> = std::fs::read_dir(&dirs.zed_extensions)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|e| e.path())
        .collect();
    exts.sort();
    let mut ext_files: Vec<PathBuf> = exts
        .iter()
        .flat_map(|e| json_files_in(&e.join("themes")))
        .collect();
    ext_files.sort();
    for p in ext_files {
        out.push((ThemeSource::ZedExtension, p));
    }
    out
}

fn entry(source: ThemeSource, path: Option<PathBuf>, theme: ThemeContent) -> CatalogEntry {
    CatalogEntry {
        name: SharedString::from(theme.name.clone()),
        appearance: theme.appearance,
        source,
        path,
        content: Arc::new(theme),
    }
}

fn load_file(source: ThemeSource, path: &Path) -> Result<Vec<CatalogEntry>, String> {
    let json = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let family = parse_family(&json)?;
    Ok(family
        .themes
        .into_iter()
        .map(|t| entry(source, Some(path.to_path_buf()), t))
        .collect())
}

/// Reads every source. A file that fails keeps its entries from `previous`.
pub fn scan(dirs: &ThemeDirs, previous: &Catalog) -> (Catalog, Vec<LoadError>) {
    let mut errors = Vec::new();
    let mut all: Vec<CatalogEntry> = Vec::new();
    for (source, path) in candidates(dirs) {
        match load_file(source, &path) {
            Ok(entries) => all.extend(entries),
            Err(message) => {
                all.extend(
                    previous
                        .entries
                        .iter()
                        .filter(|e| e.path.as_deref() == Some(path.as_path()))
                        .cloned(),
                );
                errors.push(LoadError { path, message });
            }
        }
    }
    all.extend(
        builtin_family()
            .themes
            .into_iter()
            .map(|t| entry(ThemeSource::BuiltIn, None, t)),
    );

    // Candidates are already in (source, path) order, so a stable sort by
    // source keeps "first path wins" inside a source.
    all.sort_by_key(|e| e.source);
    let mut entries: Vec<CatalogEntry> = Vec::new();
    for e in all {
        if !entries.iter().any(|k| k.name == e.name) {
            entries.push(e);
        }
    }
    entries.sort_by_key(|e| e.name.to_lowercase());
    (Catalog { entries }, errors)
}

/// What [`fingerprint`] returns.
pub type Fingerprint = Vec<(PathBuf, SystemTime, u64)>;

/// The candidate `.json` files with mtime and length, sorted. Cheap enough to
/// poll; a change means a rescan is due.
pub fn fingerprint(dirs: &ThemeDirs) -> Fingerprint {
    let mut out: Vec<_> = candidates(dirs)
        .into_iter()
        .filter_map(|(_, p)| {
            let meta = std::fs::metadata(&p).ok()?;
            Some((p, meta.modified().ok()?, meta.len()))
        })
        .collect();
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn family(names: &[&str]) -> String {
        let themes: Vec<String> = names
            .iter()
            .map(|n| {
                format!(
                    r##"{{"name":"{n}","appearance":"dark","style":{{"background":"#112233"}}}}"##
                )
            })
            .collect();
        format!(
            r#"{{"name":"F","author":"a","themes":[{}]}}"#,
            themes.join(",")
        )
    }

    fn dirs(root: &Path) -> ThemeDirs {
        ThemeDirs::for_home(root)
    }

    fn write(path: &Path, body: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    fn names(c: &Catalog) -> Vec<String> {
        c.entries().iter().map(|e| e.name.to_string()).collect()
    }

    #[test]
    fn missing_dirs_give_builtins_only() {
        let tmp = tempfile::tempdir().unwrap();
        let (c, errs) = scan(&dirs(tmp.path()), &Catalog::default());
        assert!(errs.is_empty());
        assert_eq!(names(&c), ["Xorp Dark", "Xorp Light"]);
    }

    #[test]
    fn reads_all_three_sources() {
        let tmp = tempfile::tempdir().unwrap();
        let d = dirs(tmp.path());
        write(&d.xorp.join("x.json"), &family(&["X1"]));
        write(&d.zed_user.join("u.json"), &family(&["U1"]));
        write(
            &d.zed_extensions.join("ext-a/themes/a.json"),
            &family(&["E1"]),
        );
        let (c, errs) = scan(&d, &Catalog::default());
        assert!(errs.is_empty());
        assert_eq!(c.find("X1").unwrap().source, ThemeSource::Xorp);
        assert_eq!(c.find("U1").unwrap().source, ThemeSource::ZedUser);
        assert_eq!(c.find("E1").unwrap().source, ThemeSource::ZedExtension);
        assert_eq!(c.find("Xorp Dark").unwrap().source, ThemeSource::BuiltIn);
        assert_eq!(ThemeSource::ZedExtension.label(), "Zed");
    }

    #[test]
    fn family_with_two_themes_gives_two_entries() {
        let tmp = tempfile::tempdir().unwrap();
        let d = dirs(tmp.path());
        write(&d.xorp.join("x.json"), &family(&["b-two", "A-one"]));
        let (c, _) = scan(&d, &Catalog::default());
        assert_eq!(names(&c), ["A-one", "b-two", "Xorp Dark", "Xorp Light"]);
    }

    #[test]
    fn precedence_hides_later_duplicates() {
        let tmp = tempfile::tempdir().unwrap();
        let d = dirs(tmp.path());
        write(&d.zed_user.join("u.json"), &family(&["Same", "Xorp Dark"]));
        write(&d.xorp.join("x.json"), &family(&["Same"]));
        let (c, _) = scan(&d, &Catalog::default());
        let same: Vec<_> = c.entries().iter().filter(|e| e.name == "Same").collect();
        assert_eq!(same.len(), 1);
        assert_eq!(same[0].source, ThemeSource::Xorp);
        let dark = c.find("Xorp Dark").unwrap();
        assert_eq!(dark.source, ThemeSource::ZedUser);
        assert_eq!(
            c.entries().iter().filter(|e| e.name == "Xorp Dark").count(),
            1
        );
    }

    #[test]
    fn first_path_wins_within_a_source() {
        let tmp = tempfile::tempdir().unwrap();
        let d = dirs(tmp.path());
        write(&d.xorp.join("b.json"), &family(&["Dup"]));
        write(&d.xorp.join("a.json"), &family(&["Dup"]));
        let (c, _) = scan(&d, &Catalog::default());
        assert_eq!(c.find("Dup").unwrap().path, Some(d.xorp.join("a.json")));
    }

    #[test]
    fn broken_file_keeps_last_good() {
        let tmp = tempfile::tempdir().unwrap();
        let d = dirs(tmp.path());
        let file = d.xorp.join("x.json");
        write(&file, &family(&["Keep"]));
        let (c1, errs) = scan(&d, &Catalog::default());
        assert!(errs.is_empty());

        write(&file, "{ broken");
        let (c2, errs) = scan(&d, &c1);
        assert_eq!(errs.len(), 1);
        assert_eq!(errs[0].path, file);
        let e = c2.find("Keep").expect("last good entry survives");
        assert!(e.content.style.colors.contains_key("background"));

        fs::remove_file(&file).unwrap();
        let (c3, errs) = scan(&d, &c2);
        assert!(errs.is_empty());
        assert!(c3.find("Keep").is_none());
    }

    #[test]
    fn broken_new_file_is_unlisted_with_error() {
        let tmp = tempfile::tempdir().unwrap();
        let d = dirs(tmp.path());
        write(&d.zed_user.join("bad.json"), "nope");
        let (c, errs) = scan(&d, &Catalog::default());
        assert_eq!(errs.len(), 1);
        assert_eq!(names(&c), ["Xorp Dark", "Xorp Light"]);
    }

    #[test]
    fn non_json_files_ignored() {
        let tmp = tempfile::tempdir().unwrap();
        let d = dirs(tmp.path());
        write(&d.xorp.join("x.txt"), &family(&["Nope"]));
        write(&d.xorp.join("x.json.bak"), &family(&["Nope"]));
        let (c, errs) = scan(&d, &Catalog::default());
        assert!(errs.is_empty());
        assert!(c.find("Nope").is_none());
        assert!(fingerprint(&d).is_empty());
    }

    #[test]
    fn fingerprint_changes_on_edit() {
        let tmp = tempfile::tempdir().unwrap();
        let d = dirs(tmp.path());
        let file = d.xorp.join("x.json");
        write(&file, &family(&["A"]));
        let before = fingerprint(&d);
        assert_eq!(before.len(), 1);
        write(&file, &family(&["A", "B"]));
        assert_ne!(before, fingerprint(&d));
    }
}
