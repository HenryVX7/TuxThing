use crate::model::Player;
use bytes::Bytes;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::watch;

pub mod aumid;
pub mod bitmap;

pub const MAX_PNG: u32 = 512;
pub const GOOD_PNG: u32 = 96;
pub const MAX_ENTRIES: usize = 32;
pub const MAX_PENDING: usize = 4;
pub const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
const ICON_EXTS: [&str; 2] = ["png", "svg"];
const STRIPPED_EXTS: [&str; 3] = [".png", ".svg", ".xpm"];
const MAX_DESKTOP_DEPTH: usize = 4;
const MAX_DESKTOP_FILES: usize = 10_000;
const MAX_DESKTOP_BYTES: u64 = 256 * 1024;
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(10);

pub fn content_type(path: &Path) -> &'static str {
    match extension(path).as_deref() {
        Some("png") => "image/png",
        Some("svg") => "image/svg+xml",
        _ => "application/octet-stream",
    }
}

fn extension(path: &Path) -> Option<String> {
    path.extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
}

fn is_icon_file(path: &Path) -> bool {
    extension(path).is_some_and(|e| ICON_EXTS.contains(&e.as_str())) && path.is_file()
}

pub fn icon_path(player_id: &str) -> String {
    format!("/icon/{}", crate::art::quote(player_id))
}

pub fn xdg_data_dirs(var: impl Fn(&str) -> Option<String>, home: &Path) -> Vec<PathBuf> {
    let set = |name: &str| var(name).filter(|v| !v.is_empty());
    let mut dirs = vec![
        set("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local/share")),
    ];
    let raw = set("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    dirs.extend(raw.split(':').filter(|d| !d.is_empty()).map(PathBuf::from));
    dirs.extend([
        home.join(".local/share/flatpak/exports/share"),
        PathBuf::from("/var/lib/flatpak/exports/share"),
        PathBuf::from("/usr/local/share"),
        PathBuf::from("/usr/share"),
    ]);
    let mut seen = HashSet::new();
    dirs.retain(|d| seen.insert(d.clone()));
    dirs
}

pub fn read_desktop_file(path: &Path) -> HashMap<String, String> {
    let mut text = String::new();
    let Ok(file) = fs::File::open(path) else {
        return HashMap::new();
    };
    if file
        .take(MAX_DESKTOP_BYTES)
        .read_to_string(&mut text)
        .is_err()
    {
        return HashMap::new();
    }
    parse_desktop_entry(&text)
}

fn parse_desktop_entry(text: &str) -> HashMap<String, String> {
    let mut entry = HashMap::new();
    let mut inside = false;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(section) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            inside = section == "Desktop Entry";
            continue;
        }
        if !inside {
            continue;
        }
        if let Some(at) = line.find(['=', ':']) {
            entry.insert(
                line[..at].trim().to_owned(),
                line[at + 1..].trim().to_owned(),
            );
        }
    }
    entry
}

fn desktop_files(data_dirs: &[PathBuf]) -> Vec<PathBuf> {
    fn walk(dir: &Path, depth: usize, found: &mut Vec<PathBuf>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            if found.len() >= MAX_DESKTOP_FILES {
                return;
            }
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() || (kind.is_symlink() && path.is_dir()) {
                if depth < MAX_DESKTOP_DEPTH {
                    walk(&path, depth + 1, found);
                }
            } else if path.extension().is_some_and(|e| e == "desktop") {
                found.push(path);
            }
        }
    }
    let mut files = Vec::new();
    for dir in data_dirs {
        let mut found = Vec::new();
        walk(&dir.join("applications"), 0, &mut found);
        found.sort();
        files.extend(found);
    }
    files
}

fn safe_name(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('.') && !name.contains(['/', '\\', '\0'])
}

fn stem(path: &Path) -> String {
    path.file_stem()
        .map(|s| s.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

pub fn find_desktop_file(candidates: &[String], data_dirs: &[PathBuf]) -> Option<PathBuf> {
    let candidates: Vec<&String> = candidates.iter().filter(|c| safe_name(c)).collect();
    for c in &candidates {
        for dir in data_dirs {
            let apps = dir.join("applications");
            let nested = c.replacen('-', "/", 1);
            for rel in [c.as_str(), nested.as_str()] {
                let path = apps.join(format!("{rel}.desktop"));
                if path.is_file() {
                    return Some(path);
                }
            }
        }
    }
    let lowered: Vec<String> = candidates.iter().map(|c| c.to_lowercase()).collect();
    let files = desktop_files(data_dirs);
    for c in &lowered {
        let dotted = format!(".{c}");
        if let Some(p) = files.iter().find(|p| {
            let s = stem(p);
            s == *c || s.ends_with(&dotted)
        }) {
            return Some(p.clone());
        }
    }
    for c in &lowered {
        if let Some(p) = files.iter().find(|p| {
            read_desktop_file(p)
                .get("StartupWMClass")
                .is_some_and(|w| w.to_lowercase() == *c)
        }) {
            return Some(p.clone());
        }
    }
    for c in &lowered {
        let prefix = format!("{c}-");
        if let Some(p) = files.iter().find(|p| stem(p).starts_with(&prefix)) {
            return Some(p.clone());
        }
    }
    None
}

fn size_dir(name: &str) -> Option<Option<u32>> {
    if name == "scalable" {
        return Some(None);
    }
    let digits = name.len() - name.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    let size = name[..digits].parse().ok()?;
    let mut rest = &name[digits..];
    if let Some(r) = rest.strip_prefix('x') {
        let n = r.len() - r.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        if n == 0 {
            return None;
        }
        rest = &r[n..];
    }
    if let Some(r) = rest.strip_prefix('@') {
        if r.is_empty() || !r.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        rest = "";
    }
    rest.is_empty().then_some(Some(size))
}

fn sorted_dirs(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    dirs
}

type Candidate = (Option<u32>, PathBuf);

fn theme_candidates(name: &str, theme_dir: &Path) -> Vec<Candidate> {
    let mut found = Vec::new();
    for size_path in sorted_dirs(theme_dir) {
        let Some(size) = size_path
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(size_dir)
        else {
            continue;
        };
        for context in sorted_dirs(&size_path) {
            for ext in ICON_EXTS {
                let path = context.join(format!("{name}.{ext}"));
                if path.is_file() {
                    found.push((if ext == "png" { size } else { None }, path));
                }
            }
        }
    }
    found
}

fn pick_best(found: Vec<Candidate>) -> Option<PathBuf> {
    let suffix = |p: &Path, ext: &str| p.extension().is_some_and(|e| e == ext);
    let mut pngs: Vec<(u32, PathBuf)> = found
        .iter()
        .filter_map(|(s, p)| Some((((*s)?), p.clone())).filter(|(_, p)| suffix(p, "png")))
        .collect();
    pngs.sort();
    let svg = found.iter().find(|(_, p)| suffix(p, "svg")).map(|(_, p)| p);
    let ok: Vec<&(u32, PathBuf)> = pngs.iter().filter(|(s, _)| *s <= MAX_PNG).collect();
    match (ok.last(), svg) {
        (Some((size, path)), _) if *size >= GOOD_PNG => Some(path.clone()),
        (_, Some(svg)) => Some(svg.clone()),
        (Some((_, path)), None) => Some(path.clone()),
        (None, None) => pngs.first().map(|(_, p)| p.clone()),
    }
}

pub fn current_icon_theme(home: &Path) -> Option<String> {
    for rel in [
        ".config/gtk-4.0/settings.ini",
        ".config/gtk-3.0/settings.ini",
    ] {
        let Ok(text) = fs::read(home.join(rel)) else {
            continue;
        };
        for line in String::from_utf8_lossy(&text).lines() {
            let (key, value) = line.split_once('=').unwrap_or((line, ""));
            if key.trim() == "gtk-icon-theme-name" && !value.trim().is_empty() {
                return Some(value.trim().trim_matches('"').to_owned());
            }
        }
    }
    None
}

pub fn lookup_icon(
    name: &str,
    data_dirs: &[PathBuf],
    themes: &[String],
    home: &Path,
) -> Option<PathBuf> {
    if name.is_empty() {
        return None;
    }
    if name.starts_with('/') {
        let path = PathBuf::from(name);
        return is_icon_file(&path).then_some(path);
    }
    let mut base = name;
    for ext in STRIPPED_EXTS {
        if base.to_lowercase().ends_with(ext) {
            base = &base[..base.len() - ext.len()];
        }
    }
    if !safe_name(base) {
        return None;
    }
    let mut themes: Vec<&str> = themes.iter().map(String::as_str).collect();
    if themes.is_empty() {
        themes.push("hicolor");
    }
    if !themes.contains(&"hicolor") {
        themes.push("hicolor");
    }
    let roots: Vec<PathBuf> = std::iter::once(home.join(".icons"))
        .chain(data_dirs.iter().map(|d| d.join("icons")))
        .collect();
    for theme in themes.into_iter().filter(|t| safe_name(t)) {
        let found = roots
            .iter()
            .flat_map(|root| theme_candidates(base, &root.join(theme)))
            .collect();
        if let Some(best) = pick_best(found) {
            return Some(best);
        }
    }
    data_dirs.iter().find_map(|dir| {
        ICON_EXTS
            .iter()
            .map(|ext| dir.join("pixmaps").join(format!("{base}.{ext}")))
            .find(|p| p.is_file())
    })
}

fn strip_instance(suffix: &str) -> &str {
    for (at, _) in suffix.match_indices(".instance") {
        let rest = &suffix[at + ".instance".len()..];
        let rest = rest.strip_prefix('_').unwrap_or(rest);
        if rest.starts_with(|c: char| c.is_ascii_digit()) {
            return &suffix[..at];
        }
    }
    suffix
}

#[derive(Clone, Debug)]
pub struct Resolver {
    pub data_dirs: Vec<PathBuf>,
    pub themes: Vec<String>,
    pub home: PathBuf,
}

impl Resolver {
    pub fn from_env() -> Option<Self> {
        let home = dirs::home_dir()?;
        let data_dirs = xdg_data_dirs(|name| std::env::var(name).ok(), &home);
        let themes = current_icon_theme(&home).into_iter().collect();
        Some(Self {
            data_dirs,
            themes,
            home,
        })
    }

    pub fn resolve(&self, player_id: &str, desktop_entry: &str, identity: &str) -> Option<PathBuf> {
        let suffix = player_id
            .rsplit_once("MediaPlayer2.")
            .map_or(player_id, |(_, s)| s);
        let suffix = strip_instance(suffix);
        let mut candidates: Vec<String> = Vec::new();
        let dashed = identity.to_lowercase().replace(' ', "-");
        for c in [desktop_entry, suffix, identity, dashed.as_str()] {
            if !c.is_empty() && !candidates.iter().any(|known| known == c) {
                candidates.push(c.to_owned());
            }
        }
        let lookup = |name: &str| lookup_icon(name, &self.data_dirs, &self.themes, &self.home);
        if let Some(desktop) = find_desktop_file(&candidates, &self.data_dirs)
            && let Some(path) = read_desktop_file(&desktop)
                .get("Icon")
                .and_then(|icon| lookup(icon))
        {
            return Some(path);
        }
        candidates
            .iter()
            .find_map(|c| lookup(c).or_else(|| lookup(&c.to_lowercase())))
    }
}

impl Finder for Resolver {
    fn find(&self, player_id: &str, app_id: &str, identity: &str) -> Option<Image> {
        self.resolve(player_id, app_id, identity).map(Image::File)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Image {
    File(PathBuf),
    Png(Bytes),
}

pub trait Finder: Send + Sync + 'static {
    fn find(&self, player_id: &str, app_id: &str, identity: &str) -> Option<Image>;
}

type Key = (String, String, String);

struct Entry {
    key: Key,
    image: Option<Image>,
    used: u64,
}

impl Entry {
    fn same_app(&self, key: &Key) -> bool {
        !key.1.is_empty() && self.key.1 == key.1 && self.key.2 == key.2
    }
}

#[derive(Default)]
struct Cache {
    tick: u64,
    entries: HashMap<String, Entry>,
    pending: HashSet<Key>,
}

impl Cache {
    fn insert(&mut self, key: Key, image: Option<Image>) {
        self.tick += 1;
        let used = self.tick;
        if !self.entries.contains_key(&key.0) && self.entries.len() >= MAX_ENTRIES {
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(_, e)| e.used)
                .map(|(id, _)| id.clone());
            if let Some(id) = oldest {
                self.entries.remove(&id);
            }
        }
        self.entries
            .insert(key.0.clone(), Entry { key, image, used });
    }
}

struct Inner {
    finder: Option<Arc<dyn Finder>>,
    timeout: Duration,
    cache: Mutex<Cache>,
    changed: watch::Sender<u64>,
}

#[derive(Clone)]
pub struct Icons(Arc<Inner>);

fn key_for(player: &Player) -> Key {
    (
        player.id.clone(),
        player.app_id.clone(),
        player.identity.clone(),
    )
}

fn readable(image: Image) -> Option<(Bytes, &'static str)> {
    match image {
        Image::Png(data) => (data.len() as u64 <= MAX_FILE_BYTES && bitmap::is_png(&data))
            .then_some((data, "image/png")),
        Image::File(path) => {
            if !is_icon_file(&path) {
                return None;
            }
            let mut data = Vec::new();
            fs::File::open(&path)
                .ok()?
                .take(MAX_FILE_BYTES + 1)
                .read_to_end(&mut data)
                .ok()?;
            (data.len() as u64 <= MAX_FILE_BYTES).then(|| (Bytes::from(data), content_type(&path)))
        }
    }
}

impl Icons {
    fn build(finder: Option<Arc<dyn Finder>>, timeout: Duration) -> Self {
        Self(Arc::new(Inner {
            finder,
            timeout,
            cache: Mutex::default(),
            changed: watch::Sender::new(0),
        }))
    }

    pub fn new(finder: impl Finder) -> Self {
        Self::build(Some(Arc::new(finder)), LOOKUP_TIMEOUT)
    }

    pub fn none() -> Self {
        Self::build(None, LOOKUP_TIMEOUT)
    }

    #[cfg(target_os = "linux")]
    pub fn native() -> Self {
        Resolver::from_env().map_or_else(Self::none, Self::new)
    }

    #[cfg(windows)]
    pub fn native() -> Self {
        Self::new(crate::windows::AppIcons)
    }

    #[cfg(not(any(target_os = "linux", windows)))]
    pub fn native() -> Self {
        Self::none()
    }

    fn cache(&self) -> MutexGuard<'_, Cache> {
        self.0.cache.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.0.changed.subscribe()
    }

    pub fn publish<'a>(
        &self,
        player: Option<&'a Player>,
        players: impl Iterator<Item = &'a str>,
    ) -> Option<String> {
        let live: HashSet<&str> = players.chain(player.map(|p| p.id.as_str())).collect();
        let mut cache = self.cache();
        cache.entries.retain(|id, _| live.contains(id.as_str()));
        let player = player?;
        let key = key_for(player);
        cache.tick += 1;
        let tick = cache.tick;
        let entry = cache.entries.get_mut(&player.id);
        let found = entry.map(|e| {
            e.used = tick;
            (e.key == key, e.image.is_some())
        });
        if found.is_some_and(|(same, _)| same) {
            return found
                .is_some_and(|(_, present)| present)
                .then(|| icon_path(&player.id));
        }
        let shared = cache
            .entries
            .values()
            .find(|e| e.image.is_some() && e.same_app(&key))
            .map(|e| e.image.clone());
        match shared {
            Some(image) => {
                cache.insert(key, image);
                Some(icon_path(&player.id))
            }
            None => {
                self.schedule(&mut cache, key);
                None
            }
        }
    }

    fn schedule(&self, cache: &mut Cache, key: Key) {
        let Some(finder) = self.0.finder.clone() else {
            return;
        };
        if cache.pending.contains(&key) || cache.pending.len() >= MAX_PENDING {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        cache.pending.insert(key.clone());
        let icons = self.clone();
        handle.spawn(async move {
            let lookup = key.clone();
            let mut task =
                tokio::task::spawn_blocking(move || finder.find(&lookup.0, &lookup.1, &lookup.2));
            match tokio::time::timeout(icons.0.timeout, &mut task).await {
                Ok(found) => icons.store(&key, found.ok().flatten()),
                Err(_) => {
                    log::warn!("Icon lookup for {} timed out", key.0);
                    icons.store(&key, None);
                    let _ = task.await;
                }
            }
            icons.cache().pending.remove(&key);
        });
    }

    fn store(&self, key: &Key, image: Option<Image>) {
        let found = image.is_some();
        self.cache().insert(key.clone(), image);
        if found {
            self.0.changed.send_modify(|n| *n += 1);
        }
    }

    pub fn len(&self) -> usize {
        self.cache().entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub async fn get(&self, player_id: &str) -> Option<(Bytes, &'static str)> {
        let image = self.cache().entries.get(player_id)?.image.clone()?;
        match image {
            Image::Png(_) => readable(image),
            Image::File(_) => tokio::task::spawn_blocking(move || readable(image))
                .await
                .ok()
                .flatten(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Tree {
        root: PathBuf,
        home: PathBuf,
        usr: PathBuf,
        flat_user: PathBuf,
        flat_sys: PathBuf,
    }

    impl Tree {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "tuxthing-icons-{name}-{}-{}",
                std::process::id(),
                crate::model::now_ms()
            ));
            let home = root.join("home");
            let tree = Self {
                usr: root.join("usr/share"),
                flat_user: home.join(".local/share/flatpak/exports/share"),
                flat_sys: root.join("var/flatpak/exports/share"),
                home,
                root,
            };
            for d in [
                tree.home.join(".local/share"),
                tree.usr.clone(),
                tree.flat_user.clone(),
                tree.flat_sys.clone(),
            ] {
                fs::create_dir_all(d).unwrap();
            }
            tree
        }

        fn dirs(&self) -> Vec<PathBuf> {
            vec![
                self.home.join(".local/share"),
                self.flat_user.clone(),
                self.flat_sys.clone(),
                self.usr.clone(),
            ]
        }

        fn resolver(&self) -> Resolver {
            Resolver {
                data_dirs: self.dirs(),
                themes: Vec::new(),
                home: self.home.clone(),
            }
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn write(path: PathBuf, text: &str) -> PathBuf {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        path
    }

    fn desktop(icon: &str, wmclass: Option<&str>) -> String {
        let mut s = format!("[Desktop Entry]\nType=Application\nName=App\nIcon={icon}\nExec=app\n");
        if let Some(w) = wmclass {
            s += &format!("StartupWMClass={w}\n");
        }
        s + "\n[Desktop Action new]\nName=New\nIcon=wrong\n"
    }

    #[test]
    fn data_dirs_include_flatpak_and_defaults_once() {
        let home = PathBuf::from("/h");
        let dirs = xdg_data_dirs(
            |name| (name == "XDG_DATA_DIRS").then(|| "/opt/share:/usr/share".into()),
            &home,
        );
        assert_eq!(dirs[0], home.join(".local/share"));
        assert!(dirs.contains(&PathBuf::from("/opt/share")));
        assert!(dirs.contains(&home.join(".local/share/flatpak/exports/share")));
        assert!(dirs.contains(&PathBuf::from("/var/lib/flatpak/exports/share")));
        let unique: HashSet<_> = dirs.iter().collect();
        assert_eq!(unique.len(), dirs.len());
    }

    #[test]
    fn reads_only_the_main_section() {
        let t = Tree::new("section");
        let p = write(
            t.usr.join("applications/foo.desktop"),
            &desktop("foo-icon", None),
        );
        assert_eq!(read_desktop_file(&p)["Icon"], "foo-icon");
    }

    #[test]
    fn prefers_the_largest_png_up_to_512() {
        let t = Tree::new("largest");
        write(
            t.usr.join("applications/vlc.desktop"),
            &desktop("vlc", None),
        );
        for size in [16, 48, 256, 1024] {
            write(
                t.usr
                    .join(format!("icons/hicolor/{size}x{size}/apps/vlc.png")),
                "x",
            );
        }
        let p = t
            .resolver()
            .resolve("org.mpris.MediaPlayer2.vlc", "vlc", "VLC media player")
            .unwrap();
        assert_eq!(p, t.usr.join("icons/hicolor/256x256/apps/vlc.png"));
        assert_eq!(content_type(&p), "image/png");
    }

    #[test]
    fn a_small_png_loses_to_a_scalable_svg() {
        let t = Tree::new("svg");
        write(t.usr.join("icons/hicolor/32x32/apps/mpv.png"), "x");
        write(t.usr.join("icons/hicolor/scalable/apps/mpv.svg"), "<svg/>");
        let p = lookup_icon("mpv", &t.dirs(), &[], &t.home).unwrap();
        assert_eq!(content_type(&p), "image/svg+xml");
    }

    #[cfg(unix)]
    #[test]
    fn absolute_icon_paths_need_an_image_extension() {
        let t = Tree::new("absolute");
        let icon = write(t.usr.join("share-extra/app.png"), "x");
        write(
            t.usr.join("applications/app.desktop"),
            &desktop(icon.to_str().unwrap(), None),
        );
        assert_eq!(
            t.resolver()
                .resolve("org.mpris.MediaPlayer2.app", "app", ""),
            Some(icon)
        );
        let text = write(t.usr.join("share-extra/secret.txt"), "x");
        assert_eq!(
            lookup_icon(text.to_str().unwrap(), &t.dirs(), &[], &t.home),
            None
        );
    }

    #[test]
    fn finds_flatpak_user_and_system_exports() {
        let t = Tree::new("flatpak");
        write(
            t.flat_user.join("applications/org.example.Player.desktop"),
            &desktop("org.example.Player", None),
        );
        let icon = write(
            t.flat_user
                .join("icons/hicolor/128x128/apps/org.example.Player.png"),
            "x",
        );
        assert_eq!(
            t.resolver()
                .resolve("org.mpris.MediaPlayer2.player", "org.example.Player", ""),
            Some(icon)
        );
        write(
            t.flat_sys.join("applications/com.other.App.desktop"),
            &desktop("com.other.App", None),
        );
        let svg = write(
            t.flat_sys
                .join("icons/hicolor/scalable/apps/com.other.App.svg"),
            "<svg/>",
        );
        assert_eq!(
            t.resolver()
                .resolve("org.mpris.MediaPlayer2.other", "com.other.App", ""),
            Some(svg)
        );
    }

    #[test]
    fn falls_back_to_startup_wm_class() {
        let t = Tree::new("wmclass");
        write(
            t.usr.join("applications/spotify-launcher.desktop"),
            &desktop("spotify-launcher", Some("Spotify")),
        );
        let icon = write(
            t.usr
                .join("icons/hicolor/512x512/apps/spotify-launcher.png"),
            "x",
        );
        assert_eq!(
            t.resolver()
                .resolve("org.mpris.MediaPlayer2.spotify", "spotify", "Spotify"),
            Some(icon)
        );
    }

    #[test]
    fn matches_the_last_reverse_dns_component() {
        let t = Tree::new("rdns");
        write(
            t.usr.join("applications/org.gnome.Lollypop.desktop"),
            &desktop("lolly", None),
        );
        let icon = write(t.usr.join("icons/hicolor/64x64/apps/lolly.png"), "x");
        let found = find_desktop_file(&["lollypop".into()], &t.dirs()).unwrap();
        assert_eq!(found.file_name().unwrap(), "org.gnome.Lollypop.desktop");
        assert_eq!(
            t.resolver()
                .resolve("org.mpris.MediaPlayer2.Lollypop", "", "Lollypop"),
            Some(icon)
        );
    }

    #[test]
    fn falls_back_to_pixmaps_and_plain_names() {
        let t = Tree::new("pixmaps");
        write(
            t.usr.join("applications/old.desktop"),
            &desktop("oldapp", None),
        );
        let pixmap = write(t.usr.join("pixmaps/oldapp.png"), "x");
        assert_eq!(
            t.resolver()
                .resolve("org.mpris.MediaPlayer2.old", "old", ""),
            Some(pixmap)
        );
        let cmus = write(t.usr.join("icons/hicolor/256x256/apps/cmus.png"), "x");
        assert_eq!(
            t.resolver().resolve("org.mpris.MediaPlayer2.cmus", "", ""),
            Some(cmus)
        );
    }

    #[test]
    fn strips_instance_suffixes_and_icon_extensions() {
        let t = Tree::new("instance");
        write(
            t.usr.join("applications/firefox.desktop"),
            &desktop("firefox", None),
        );
        let icon = write(t.usr.join("icons/hicolor/128x128/apps/firefox.png"), "x");
        assert_eq!(
            t.resolver()
                .resolve("org.mpris.MediaPlayer2.firefox.instance_1_42", "", ""),
            Some(icon)
        );
        write(
            t.usr.join("applications/ext.desktop"),
            &desktop("ext.png", None),
        );
        let ext = write(t.usr.join("icons/hicolor/128x128/apps/ext.png"), "x");
        assert_eq!(
            t.resolver()
                .resolve("org.mpris.MediaPlayer2.ext", "ext", ""),
            Some(ext)
        );
        assert_eq!(strip_instance("chromium.instance123"), "chromium");
        assert_eq!(strip_instance("app.instances"), "app.instances");
    }

    #[test]
    fn prefers_the_current_theme_over_hicolor() {
        let t = Tree::new("theme");
        write(t.usr.join("icons/hicolor/256x256/apps/app.png"), "x");
        let themed = write(t.home.join(".icons/MyTheme/128x128/apps/app.png"), "x");
        assert_eq!(
            lookup_icon("app", &t.dirs(), &["MyTheme".into()], &t.home),
            Some(themed)
        );
        write(
            t.home.join(".config/gtk-3.0/settings.ini"),
            "[Settings]\ngtk-icon-theme-name=MyTheme\n",
        );
        assert_eq!(current_icon_theme(&t.home).as_deref(), Some("MyTheme"));
    }

    #[test]
    fn returns_nothing_when_nothing_matches_or_names_escape() {
        let t = Tree::new("none");
        assert_eq!(
            t.resolver()
                .resolve("org.mpris.MediaPlayer2.nothing", "nothing", "Nothing"),
            None
        );
        write(t.root.join("outside/evil.desktop"), &desktop("evil", None));
        write(t.usr.join("icons/hicolor/256x256/apps/evil.png"), "x");
        assert_eq!(
            find_desktop_file(&["../../../outside/evil".into()], &t.dirs()),
            None
        );
        assert_eq!(lookup_icon("../evil", &t.dirs(), &[], &t.home), None);
    }

    #[test]
    fn size_directories_follow_the_theme_layout() {
        assert_eq!(size_dir("48x48"), Some(Some(48)));
        assert_eq!(size_dir("48x48@2"), Some(Some(48)));
        assert_eq!(size_dir("64"), Some(Some(64)));
        assert_eq!(size_dir("scalable"), Some(None));
        assert_eq!(size_dir("symbolic"), None);
        assert_eq!(size_dir("48x"), None);
    }

    fn player(id: &str, entry: &str) -> Player {
        Player {
            id: id.into(),
            app_id: entry.into(),
            ..Default::default()
        }
    }

    async fn settle(icons: &Icons) {
        for _ in 0..200 {
            if icons.cache().pending.is_empty() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("icon lookups did not finish");
    }

    #[tokio::test]
    async fn publishes_after_lookup_serves_and_prunes_departed_players() {
        let t = Tree::new("cache");
        write(t.usr.join("icons/hicolor/128x128/apps/vlc.png"), "png");
        let icons = Icons::new(t.resolver());
        let mut changed = icons.subscribe();
        let vlc = player("org.mpris.MediaPlayer2.vlc", "vlc");
        assert_eq!(icons.publish(Some(&vlc), std::iter::empty()), None);
        settle(&icons).await;
        assert!(changed.has_changed().unwrap());
        changed.mark_unchanged();
        assert_eq!(
            icons.publish(Some(&vlc), std::iter::empty()).as_deref(),
            Some("/icon/org.mpris.MediaPlayer2.vlc")
        );
        let (body, kind) = icons.get(&vlc.id).await.unwrap();
        assert_eq!((&body[..], kind), (&b"png"[..], "image/png"));
        let other = player("org.mpris.MediaPlayer2.none", "");
        icons.publish(Some(&other), std::iter::once(vlc.id.as_str()));
        settle(&icons).await;
        assert!(!changed.has_changed().unwrap());
        assert_eq!(icons.len(), 2);
        icons.publish(None, std::iter::once(other.id.as_str()));
        assert_eq!(icons.len(), 1);
        assert!(icons.get(&vlc.id).await.is_none());
    }

    #[tokio::test]
    async fn the_cache_stays_bounded() {
        let t = Tree::new("bounded");
        let icons = Icons::new(t.resolver());
        let ids: Vec<String> = (0..MAX_ENTRIES * 2).map(|i| format!("p{i}")).collect();
        for id in &ids {
            icons.publish(Some(&player(id, "")), ids.iter().map(String::as_str));
            settle(&icons).await;
        }
        assert_eq!(icons.len(), MAX_ENTRIES);
    }

    #[tokio::test]
    async fn oversized_or_replaced_files_are_not_served() {
        let t = Tree::new("oversized");
        let path = write(t.usr.join("icons/hicolor/128x128/apps/big.png"), "x");
        let icons = Icons::new(t.resolver());
        let big = player("org.mpris.MediaPlayer2.big", "");
        icons.publish(Some(&big), std::iter::empty());
        settle(&icons).await;
        fs::write(&path, vec![0u8; MAX_FILE_BYTES as usize + 1]).unwrap();
        assert!(icons.get(&big.id).await.is_none());
        fs::remove_file(&path).unwrap();
        assert!(icons.get(&big.id).await.is_none());
    }

    #[test]
    fn without_a_resolver_nothing_is_published() {
        let icons = Icons::none();
        let p = player("x", "");
        assert_eq!(icons.publish(Some(&p), std::iter::empty()), None);
        assert!(icons.is_empty());
    }

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\nrest";

    struct Fixed {
        image: Option<Image>,
        delay: Duration,
        calls: Arc<AtomicUsize>,
    }

    impl Finder for Fixed {
        fn find(&self, _: &str, _: &str, _: &str) -> Option<Image> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(self.delay);
            self.image.clone()
        }
    }

    fn fixed(
        image: Option<Image>,
        delay: Duration,
        timeout: Duration,
    ) -> (Icons, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let finder = Fixed {
            image,
            delay,
            calls: calls.clone(),
        };
        (Icons::build(Some(Arc::new(finder)), timeout), calls)
    }

    fn png(data: &[u8]) -> Option<Image> {
        Some(Image::Png(Bytes::copy_from_slice(data)))
    }

    #[tokio::test]
    async fn serves_found_png_bytes_only_while_the_player_is_listed() {
        let (icons, _) = fixed(png(PNG), Duration::ZERO, LOOKUP_TIMEOUT);
        let spotify = player("smtc:Spotify.exe", "Spotify.exe");
        icons.publish(Some(&spotify), std::iter::empty());
        settle(&icons).await;
        assert_eq!(
            icons.publish(Some(&spotify), std::iter::empty()).as_deref(),
            Some("/icon/smtc%3ASpotify.exe")
        );
        let (body, kind) = icons.get(&spotify.id).await.unwrap();
        assert_eq!((&body[..], kind), (PNG, "image/png"));
        icons.publish(None, std::iter::empty());
        assert!(icons.get(&spotify.id).await.is_none());
    }

    #[tokio::test]
    async fn bytes_that_are_not_png_or_too_large_are_not_served() {
        let mut big = PNG.to_vec();
        big.resize(MAX_FILE_BYTES as usize + 1, 0);
        for data in [&b"GIF89a"[..], &big] {
            let (icons, _) = fixed(png(data), Duration::ZERO, LOOKUP_TIMEOUT);
            let p = player("smtc:x", "x");
            icons.publish(Some(&p), std::iter::empty());
            settle(&icons).await;
            assert!(icons.get(&p.id).await.is_none());
        }
    }

    #[tokio::test]
    async fn players_of_the_same_app_share_one_lookup() {
        let (icons, calls) = fixed(png(PNG), Duration::ZERO, LOOKUP_TIMEOUT);
        let first = player("smtc:Spotify.exe", "Spotify.exe");
        let second = player("smtc:Spotify.exe#2", "Spotify.exe");
        let ids = [first.id.as_str(), second.id.as_str()];
        icons.publish(Some(&first), ids.into_iter());
        settle(&icons).await;
        assert_eq!(
            icons.publish(Some(&second), ids.into_iter()).as_deref(),
            Some("/icon/smtc%3ASpotify.exe%232")
        );
        assert!(icons.get(&second.id).await.is_some());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let unnamed = player("smtc:unknown", "");
        icons.publish(Some(&unnamed), std::iter::once(unnamed.id.as_str()));
        settle(&icons).await;
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn a_slow_lookup_gives_no_icon_and_holds_its_slot_until_it_ends() {
        let delay = Duration::from_millis(300);
        let (icons, calls) = fixed(png(PNG), delay, Duration::from_millis(20));
        let changed = icons.subscribe();
        let slow = player("smtc:slow", "slow");
        icons.publish(Some(&slow), std::iter::empty());
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(icons.len(), 1);
        assert_eq!(icons.cache().pending.len(), 1);
        assert_eq!(icons.publish(Some(&slow), std::iter::empty()), None);
        settle(&icons).await;
        assert!(!changed.has_changed().unwrap());
        assert!(icons.get(&slow.id).await.is_none());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}
