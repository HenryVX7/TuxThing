const MOZILLA_PRIVATE: &str = ";PrivateBrowsingAUMID";
const GUID_GROUPS: [usize; 5] = [8, 4, 4, 4, 12];
const VAGUE_NAMES: [&str; 2] = ["app", "unknown"];
const WORD_BREAKS: [char; 4] = ['.', ' ', '_', '-'];
const KNOWN_APPS: [(&str, &str); 24] = [
    ("msedge", "Microsoft Edge"),
    ("msedgebeta", "Microsoft Edge Beta"),
    ("msedgedev", "Microsoft Edge Dev"),
    ("msedgecanary", "Microsoft Edge Canary"),
    ("chrome", "Google Chrome"),
    ("chromebeta", "Google Chrome Beta"),
    ("chromedev", "Google Chrome Dev"),
    ("chromecanary", "Google Chrome Canary"),
    ("chromium", "Chromium"),
    ("firefox", "Firefox"),
    ("brave", "Brave"),
    ("opera", "Opera"),
    ("operagx", "Opera GX"),
    ("spotify", "Spotify"),
    ("spotifyab.spotifymusic", "Spotify"),
    ("microsoft.zunemusic", "Media Player"),
    ("microsoft.zunevideo", "Movies & TV"),
    ("vlc", "VLC media player"),
    ("videolan.vlc", "VLC media player"),
    ("foobar2000", "foobar2000"),
    ("itunes", "iTunes"),
    ("appleinc.applemusicwin", "Apple Music"),
    ("musicbee", "MusicBee"),
    ("aimp", "AIMP"),
];

#[derive(Debug, PartialEq, Eq)]
pub enum Origin<'a> {
    Packaged,
    Mozilla(&'a str),
    KnownFolder(u128, &'a str),
    Path(&'a str),
    Named,
}

pub fn stem(name: &str) -> &str {
    let base = name
        .trim()
        .rsplit(['\\', '/', '!'])
        .next()
        .unwrap_or_default();
    match base.rsplit_once('.') {
        Some((stem, ext)) if ext.eq_ignore_ascii_case("exe") => stem,
        _ => base,
    }
}

pub fn mozilla_hash(aumid: &str) -> Option<&str> {
    let hash = aumid.strip_suffix(MOZILLA_PRIVATE).unwrap_or(aumid);
    (hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit())).then_some(hash)
}

fn guid(text: &str) -> Option<u128> {
    let inner = text.strip_prefix('{')?.strip_suffix('}')?;
    let groups: Vec<&str> = inner.split('-').collect();
    let shaped = groups.iter().map(|g| g.len()).eq(GUID_GROUPS);
    if !shaped || !groups.concat().bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u128::from_str_radix(&groups.concat(), 16).ok()
}

fn local_exe(path: &str) -> bool {
    let parts: Vec<&str> = path.split(['\\', '/']).collect();
    path.to_ascii_lowercase().ends_with(".exe")
        && !path.starts_with(['\\', '/'])
        && !parts
            .iter()
            .any(|p| p.is_empty() || *p == "." || *p == "..")
}

fn drive_path(aumid: &str) -> bool {
    let bytes = aumid.as_bytes();
    bytes.len() > 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'\\'
}

pub fn is_local_exe(path: &str) -> bool {
    drive_path(path) && local_exe(&path[3..])
}

pub fn origin(aumid: &str) -> Origin<'_> {
    if let Some(hash) = mozilla_hash(aumid) {
        return Origin::Mozilla(hash);
    }
    if let Some((folder, rest)) = aumid.split_once("}\\")
        && let Some(id) = guid(&format!("{folder}}}"))
    {
        return if local_exe(rest) {
            Origin::KnownFolder(id, rest)
        } else {
            Origin::Named
        };
    }
    if drive_path(aumid) {
        return if is_local_exe(aumid) {
            Origin::Path(aumid)
        } else {
            Origin::Named
        };
    }
    if aumid.contains('!') {
        return Origin::Packaged;
    }
    Origin::Named
}

fn package_parts(aumid: &str) -> (&str, &str) {
    let (family, app) = aumid.split_once('!').unwrap_or((aumid, ""));
    (family.split_once('_').map_or(family, |(f, _)| f), app)
}

fn known(key: &str) -> Option<&'static str> {
    KNOWN_APPS
        .iter()
        .find(|(id, _)| id.eq_ignore_ascii_case(key.trim()))
        .map(|(_, name)| *name)
}

pub fn known_name(aumid: &str) -> Option<&'static str> {
    if origin(aumid) == Origin::Packaged {
        return known(package_parts(aumid).0);
    }
    let base = stem(aumid);
    known(base).or_else(|| known(base.split(WORD_BREAKS).next().unwrap_or(base)))
}

fn title_case(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut start = true;
    for c in name.chars() {
        if start {
            out.extend(c.to_uppercase());
        } else {
            out.push(c);
        }
        start = matches!(c, ' ' | '_' | '-');
    }
    out
}

pub fn display_name(aumid: &str, packaged: impl FnOnce() -> Option<String>) -> String {
    if let Some(name) = known_name(aumid) {
        return name.to_owned();
    }
    let raw = if origin(aumid) == Origin::Packaged {
        if let Some(name) = packaged().filter(|n| !n.trim().is_empty()) {
            return name.trim().to_owned();
        }
        let (family, app) = package_parts(aumid);
        if app.is_empty() || app.eq_ignore_ascii_case("app") {
            family.rsplit_once('.').map_or(family, |(_, name)| name)
        } else {
            app
        }
    } else {
        stem(aumid)
    };
    title_case(raw.trim())
}

pub fn exe_names(aumid: &str, name: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let mut add = |candidate: &str| {
        let candidate = candidate.trim().to_lowercase();
        let usable = !candidate.is_empty()
            && !VAGUE_NAMES.contains(&candidate.as_str())
            && !candidate.contains(['\\', '/', ':', '\0'])
            && !candidate.starts_with('.');
        if usable && !found.contains(&candidate) {
            found.push(candidate);
        }
    };
    match origin(aumid) {
        Origin::Mozilla(_) => {}
        Origin::Packaged => {
            let (family, app) = package_parts(aumid);
            for part in [app, family] {
                add(part.rsplit('.').next().unwrap_or(part));
            }
        }
        Origin::KnownFolder(..) | Origin::Path(_) | Origin::Named => {
            let base = stem(aumid);
            add(base);
            if let Some((first, _)) = base.split_once('.') {
                add(first);
            }
        }
    }
    add(name);
    add(&name.replace(' ', ""));
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stems_executables_paths_and_packaged_ids() {
        assert_eq!(stem("Spotify.exe"), "Spotify");
        assert_eq!(stem(r"C:\Apps\vlc.EXE"), "vlc");
        assert_eq!(stem("Microsoft.ZuneMusic_8wekyb3d8bbwe!App"), "App");
        assert_eq!(stem("Chrome"), "Chrome");
    }

    fn name(aumid: &str) -> String {
        display_name(aumid, || None)
    }

    #[test]
    fn names_known_players_like_windows_does() {
        for (aumid, expected) in [
            ("MSEdge", "Microsoft Edge"),
            ("msedge.exe", "Microsoft Edge"),
            ("MSEdgeBeta", "Microsoft Edge Beta"),
            ("Chrome", "Google Chrome"),
            ("chrome", "Google Chrome"),
            ("Chrome.QZ3ABCDEFG", "Google Chrome"),
            (
                r"C:\Program Files\Google\Chrome\Application\chrome.exe",
                "Google Chrome",
            ),
            ("firefox.exe", "Firefox"),
            ("Brave", "Brave"),
            ("Brave.K4HJ2", "Brave"),
            ("opera.exe", "Opera"),
            ("Opera Software.Opera.0123", "Opera"),
            ("OperaGX", "Opera GX"),
            ("Spotify.exe", "Spotify"),
            ("SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify", "Spotify"),
            (
                "Microsoft.ZuneMusic_8wekyb3d8bbwe!Microsoft.ZuneMusic",
                "Media Player",
            ),
            ("Microsoft.ZuneMusic_8wekyb3d8bbwe!App", "Media Player"),
            (
                r"{6D809377-6AF0-444B-8957-A3773F02200E}\VideoLAN\VLC\vlc.exe",
                "VLC media player",
            ),
            ("vlc.exe", "VLC media player"),
            ("VideoLAN.VLC_paz6r1rewnh0a!App", "VLC media player"),
            (r"C:\Program Files\foobar2000\foobar2000.exe", "foobar2000"),
            ("foobar2000.exe", "foobar2000"),
        ] {
            assert_eq!(name(aumid), expected, "{aumid}");
        }
    }

    #[test]
    fn title_cases_unknown_executables() {
        assert_eq!(name("musicplayer.exe"), "Musicplayer");
        assert_eq!(name(r"C:\Apps\my-player\my_player.EXE"), "My_Player");
        assert_eq!(name("strawberry"), "Strawberry");
        assert_eq!(name("MusicBox"), "MusicBox");
        assert_eq!(name("unknown"), "Unknown");
        assert_eq!(name("308046B0AF4A39CB"), "308046B0AF4A39CB");
    }

    #[test]
    fn asks_windows_only_for_unknown_packaged_apps() {
        assert_eq!(
            display_name("Contoso.Tunes_abc123!App", || Some(
                " Contoso Tunes ".into()
            )),
            "Contoso Tunes"
        );
        assert_eq!(display_name("Contoso.Tunes_abc123!App", || None), "Tunes");
        assert_eq!(
            display_name("Contoso.Tunes_abc123!Player", || Some(String::new())),
            "Player"
        );
        assert_eq!(
            display_name("Microsoft.ZuneMusic_8wekyb3d8bbwe!App", || panic!("asked")),
            "Media Player"
        );
        assert_eq!(display_name("tunes.exe", || panic!("asked")), "Tunes");
    }

    #[test]
    fn friendly_names_keep_the_raw_executable_first_for_icons() {
        assert_eq!(
            exe_names("MSEdge", &name("MSEdge")),
            ["msedge", "microsoft edge", "microsoftedge"]
        );
        assert_eq!(
            exe_names("Chrome", &name("Chrome")),
            ["chrome", "google chrome", "googlechrome"]
        );
        assert_eq!(
            exe_names(
                "Microsoft.ZuneMusic_8wekyb3d8bbwe!App",
                &name("Microsoft.ZuneMusic_8wekyb3d8bbwe!App")
            ),
            ["zunemusic", "media player", "mediaplayer"]
        );
    }

    #[test]
    fn sorts_source_ids_by_where_their_icon_lives() {
        assert_eq!(
            origin("SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify"),
            Origin::Packaged
        );
        assert_eq!(
            origin("308046B0AF4A39CB;PrivateBrowsingAUMID"),
            Origin::Mozilla("308046B0AF4A39CB")
        );
        assert_eq!(
            origin(r"{6D809377-6AF0-444B-8957-A3773F02200E}\VideoLAN\VLC\vlc.exe"),
            Origin::KnownFolder(
                0x6D809377_6AF0_444B_8957_A3773F02200E,
                r"VideoLAN\VLC\vlc.exe"
            )
        );
        assert_eq!(
            origin(r"C:\Program Files\foobar2000\foobar2000.exe"),
            Origin::Path(r"C:\Program Files\foobar2000\foobar2000.exe")
        );
        for named in ["Spotify.exe", "MSEdge", "Chrome", "308046B0AF4A39C"] {
            assert_eq!(origin(named), Origin::Named, "{named}");
        }
    }

    #[test]
    fn refuses_network_relative_and_non_executable_paths() {
        for aumid in [
            r"\\server\share\evil.exe",
            r"C:\Apps\..\evil.exe",
            r"C:\Apps\notes.txt",
            r"{6D809377-6AF0-444B-8957-A3773F02200E}\..\evil.exe",
            r"{6D809377-6AF0-444B-8957-A3773F02200E}\\server\evil.exe",
            r"{6D809377-6AF0-444B-8957}\VLC\vlc.exe",
            r"{XD809377-6AF0-444B-8957-A3773F02200E}\VLC\vlc.exe",
        ] {
            assert!(
                matches!(origin(aumid), Origin::Named),
                "{aumid} was {:?}",
                origin(aumid)
            );
        }
    }

    #[test]
    fn only_local_drive_executables_are_opened() {
        assert!(is_local_exe(
            r"C:\Users\me\AppData\Roaming\Spotify\Spotify.exe"
        ));
        assert!(!is_local_exe(r"\\server\share\Spotify.exe"));
        assert!(!is_local_exe(r"C:\Apps\..\Spotify.exe"));
        assert!(!is_local_exe(r"C:\Apps\Spotify.dll"));
        assert!(!is_local_exe("Spotify.exe"));
    }

    #[test]
    fn names_the_executables_to_look_for() {
        assert_eq!(exe_names("Spotify.exe", "Spotify"), ["spotify"]);
        assert_eq!(exe_names("MSEdge", "MSEdge"), ["msedge"]);
        assert_eq!(
            exe_names("Chrome.QZ3AB", "Chrome"),
            ["chrome.qz3ab", "chrome"]
        );
        assert_eq!(
            exe_names("SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify", "Spotify"),
            ["spotify", "spotifymusic"]
        );
        assert_eq!(
            exe_names("Microsoft.ZuneMusic_8wekyb3d8bbwe!App", "ZuneMusic"),
            ["zunemusic"]
        );
        assert_eq!(
            exe_names("308046B0AF4A39CB", "Firefox Nightly"),
            ["firefox nightly", "firefoxnightly"]
        );
        assert_eq!(
            exe_names(
                r"{6D809377-6AF0-444B-8957-A3773F02200E}\VideoLAN\VLC\vlc.exe",
                "vlc"
            ),
            ["vlc"]
        );
        assert!(exe_names("unknown", "unknown").is_empty());
    }
}
