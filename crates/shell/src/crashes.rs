//! The renderers' crash dumps (M34.4, D34, docs/design/processes.md,
//! "Crashes"): the folder they go to, beside the profile, their names,
//! how much of them is kept, and the text file of a panic's message
//! beside a dump. The browser writes them (the platform module), to
//! that folder alone; nothing sends them anywhere: no code reads them
//! but the process checks', nor does any reach the network. For whoever
//! gives `MiniDumpWriteDump` a callback: `windows-sys`'s x86-64
//! `MINIDUMP_THREAD_CALLBACK` is not packed to four bytes as dbghelp's
//! is (`pshpack4.h`), so its stack's bounds read through it are not the
//! thread's (found trying to cut an overflow's stack from its dump, G253).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

/// The most of the browser's own panics that are kept, and that one run of
/// it tells.
const MAX_PANICS: usize = 20;

/// The most of one that is kept, in bytes: a page's text may be in it.
const MAX_PANIC_BYTES: usize = 256 * 1024;

/// The most the dumps and their messages may hold together, in bytes:
/// past it, the oldest go (G253; a dump of a renderer's stack overflow
/// was its whole stack's, some 40 MiB, before its stack was cut).
pub(crate) const MAX_CRASH_BYTES: u64 = 200 << 20;

/// The folder the dumps go to beside the profile in `profile`.
pub(crate) fn beside(profile: &Path) -> Option<PathBuf> {
    Some(profile.parent()?.join("Crashes"))
}

/// The name of the dump of renderer process `id`, made `millis` after the
/// epoch: in the order of their making, as their names sort.
pub(crate) fn dump_name(millis: u128, id: u32) -> String {
    format!("renderer-{millis:013}-{id}.dmp")
}

/// Has each panic of this process told in a file of its own in `dir`, as
/// well as on standard error: started from no console, the browser has no
/// other place to say it. In none when nothing is kept.
pub(crate) fn keep_panics(dir: Option<PathBuf>) {
    let Some(dir) = dir else {
        return;
    };
    let told = AtomicUsize::new(0);
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        previous(info);
        let number = told.fetch_add(1, Ordering::Relaxed);
        if number < MAX_PANICS {
            let backtrace = std::backtrace::Backtrace::force_capture();
            let millis = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |since| since.as_millis());
            let name = panic_name(millis, std::process::id(), number);
            tell_panic(&dir, &name, &format!("{info}\n{backtrace}"));
        }
    }));
}

/// The name of the file of panic `number` of browser process `id`: in the
/// order of their making, as their names sort.
fn panic_name(millis: u128, id: u32, number: usize) -> String {
    format!("browser-{millis:013}-{id}-{number:02}.txt")
}

/// Writes `text`, cut at [`MAX_PANIC_BYTES`], to file `name` in `dir`, and lets the oldest such files go
/// past [`MAX_PANICS`]. What goes wrong is nobody's to hear.
fn tell_panic(dir: &Path, name: &str, text: &str) {
    let _ = std::fs::create_dir_all(dir);
    let kept = &text.as_bytes()[..text.len().min(MAX_PANIC_BYTES)];
    let _ = std::fs::write(dir.join(name), kept);
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut told: Vec<_> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.file_name())
        .filter(|name| {
            name.to_str()
                .is_some_and(|name| name.starts_with("browser-") && name.ends_with(".txt"))
        })
        .collect();
    told.sort();
    for old in &told[..told.len().saturating_sub(MAX_PANICS)] {
        let _ = std::fs::remove_file(dir.join(old));
    }
}

/// Removes the oldest dumps in `dir`, and their messages, past the
/// newest that hold `keep` bytes together at most. Only Windows writes
/// dumps yet (G113).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn prune(dir: &Path, keep: u64) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut dumps: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension().is_some_and(|extension| extension == "dmp")
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("renderer-"))
        })
        .collect();
    dumps.sort();
    let size = |path: &Path| std::fs::metadata(path).map_or(0, |meta| meta.len());
    let mut held = 0u64;
    let mut kept = dumps.len();
    for (at, dump) in dumps.iter().enumerate().rev() {
        held = held.saturating_add(size(dump) + size(&dump.with_extension("txt")));
        if held > keep {
            break;
        }
        kept = at;
    }
    for dump in &dumps[..kept] {
        let _ = std::fs::remove_file(dump);
        let _ = std::fs::remove_file(dump.with_extension("txt"));
    }
}

/// A renderer's panic message as the file beside its dump keeps it: what
/// the renderer wrote, which is not trusted, its control characters but
/// line breaks and tabs dropped.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn message_text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_dumps_go_beside_the_profile() {
        let profile = Path::new("data").join("SilverBrowser").join("Profile");
        assert_eq!(
            beside(&profile),
            Some(Path::new("data").join("SilverBrowser").join("Crashes"))
        );
    }

    #[test]
    fn the_oldest_dumps_go_past_the_most_bytes_kept() {
        let dir = std::env::temp_dir().join(format!("silver-prune-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a folder");
        // Ten dumps of 90 bytes and their messages of 10: the newest
        // eight fit in 800.
        for at in 0..10u128 {
            let dump = dir.join(dump_name(1_000 + at * 100, 7));
            std::fs::write(&dump, [0u8; 90]).expect("written");
            std::fs::write(dump.with_extension("txt"), [b'm'; 10]).expect("written");
        }
        std::fs::write(dir.join("other.dmp"), b"not ours").expect("written");
        prune(&dir, 800);
        let mut left: Vec<String> = std::fs::read_dir(&dir)
            .expect("listed")
            .map(|entry| {
                entry
                    .expect("an entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        left.sort();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(left.len(), 8 * 2 + 1, "{left:?}");
        assert!(!left.contains(&dump_name(1_000, 7)), "{left:?}");
        assert!(!left.contains(&"renderer-0000000001100-7.txt".to_owned()));
        assert!(left.contains(&dump_name(1_200, 7)), "{left:?}");
        assert!(left.contains(&"other.dmp".to_owned()));
    }

    #[test]
    fn the_newest_panics_are_kept_and_nothing_else_goes() {
        let dir = std::env::temp_dir().join(format!("silver-panics-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let folder = dir.join("Crashes");
        tell_panic(&folder, "browser-notes.md", "not ours");
        for at in 0..MAX_PANICS + 3 {
            let name = panic_name(1_000 + at as u128, 7, at);
            tell_panic(&folder, &name, &format!("panic {at}"));
        }
        let mut left: Vec<String> = std::fs::read_dir(&folder)
            .expect("listed")
            .map(|entry| entry.expect("an entry").file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .collect();
        left.sort();
        let newest = std::fs::read_to_string(folder.join(panic_name(1_022, 7, 22)));
        let long = panic_name(1_023, 7, 23);
        tell_panic(&folder, &long, &"long ".repeat(MAX_PANIC_BYTES));
        let long = std::fs::metadata(folder.join(long)).map(|file| file.len());
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(left.len(), MAX_PANICS + 1, "{left:?}");
        assert_eq!(left[0], panic_name(1_003, 7, 3));
        assert!(left.contains(&"browser-notes.md".to_owned()));
        assert_eq!(newest.ok().as_deref(), Some("panic 22"));
        assert_eq!(long.ok(), Some(MAX_PANIC_BYTES as u64));
    }

    #[test]
    fn a_panic_is_told_in_a_file() {
        let dir = std::env::temp_dir().join(format!("silver-panic-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        keep_panics(Some(dir.clone()));
        let panicked = std::thread::spawn(|| panic!("told in a file")).join();
        // The hook before it again.
        let _ = std::panic::take_hook();
        assert!(panicked.is_err());
        // Another test's panic, meanwhile, is told there too.
        let told: Vec<String> = std::fs::read_dir(&dir)
            .expect("the folder")
            .filter_map(|entry| std::fs::read_to_string(entry.ok()?.path()).ok())
            .filter(|text| text.contains("told in a file"))
            .collect();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(told[0].contains("crashes.rs"), "{told:?}");
    }

    #[test]
    fn a_message_keeps_no_control_characters_but_line_breaks() {
        assert_eq!(
            message_text(b"panicked at\n\tx\x1b[31m\x07 \xff"),
            "panicked at\n\tx[31m \u{FFFD}"
        );
    }
}
