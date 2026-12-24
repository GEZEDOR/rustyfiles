use std::ffi::OsString;
use std::os::windows::fs::MetadataExt;
use std::path::{Component, Path, PathBuf, Prefix};

use gpui::*;
use crate::t;

pub(crate) const CAPABILITY: &str = "script-launch";

pub(crate) fn is_batch(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
}

pub(crate) fn is_script(path: &Path) -> bool {
    is_batch(path) || path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("ps1") || ext.eq_ignore_ascii_case("sh"))
}

fn fixed_drive(path: &Path) -> bool {
    use windows::Win32::Storage::FileSystem::GetDriveTypeW;
    use windows::core::PCWSTR;

    let Some(Component::Prefix(prefix)) = path.components().next() else { return false };
    let letter = match prefix.kind() {
        Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => letter,
        _ => return false,
    };
    let root = [letter as u16, b':' as u16, b'\\' as u16, 0];
    path.is_absolute() && unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) } == 3
}

fn safe_local_script(path: &Path) -> bool {
    if !is_script(path) || !fixed_drive(path) || path.components().any(|part| matches!(part, Component::Normal(name) if name.to_string_lossy().contains(':'))) {
        return false;
    }
    let Ok(meta) = std::fs::symlink_metadata(path) else { return false };
    if !meta.is_file() || meta.file_attributes() & (0x400 | 0x1000 | 0x400000 | 0x100000) != 0 {
        return false;
    }
    let Ok(real) = path.canonicalize() else { return false };
    if !fixed_drive(&real) {
        return false;
    }
    let mut zone = path.as_os_str().to_owned();
    zone.push(":Zone.Identifier");
    matches!(std::fs::File::open(zone), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
}

#[derive(Debug)]
enum LaunchError {
    Incompatible,
    Unsafe,
    Start(std::io::Error),
}

fn script_args(path: &Path, lang: &str, theme: crate::settings::ThemePref) -> Vec<OsString> {
    vec!["--theme".into(), theme.code().into(), "--lang".into(), lang.into(), "--script".into(), path.as_os_str().to_owned()]
}

fn run(path: &Path, lang: &str, theme: crate::settings::ThemePref) -> Result<(), LaunchError> {
    let exe = crate::addons::program_with_capability(crate::ctx_menu::INALTERM, CAPABILITY).ok_or(LaunchError::Incompatible)?;
    if !safe_local_script(path) {
        return Err(LaunchError::Unsafe);
    }
    std::process::Command::new(exe).args(script_args(path, lang, theme)).spawn().map_err(LaunchError::Start)?;
    Ok(())
}

fn should_try_default(path: &Path, has_custom_program: bool) -> bool {
    is_batch(path) && !has_custom_program
}

pub(crate) fn open_default(path: PathBuf, key: rf_core::SortKey, ascending: bool, cx: &mut App) {
    let lang = crate::i18n::active().code().to_string();
    let theme = crate::settings::theme_override();
    cx.spawn(async move |cx| {
        let candidate = path.clone();
        let ran = cx.background_spawn(async move {
            if !should_try_default(&candidate, !rf_win::openrules::programs_for(&candidate).is_empty()) {
                return false;
            }
            match run(&candidate, &lang, theme) {
                Ok(()) => {
                    rf_win::shell::note_recent(&candidate);
                    true
                }
                Err(_) => false,
            }
        }).await;
        if !ran {
            cx.update(|cx| crate::folder_view::open_in_background_sorted(path, key, ascending, cx));
        }
    }).detach();
}

pub(crate) fn run_explicit(path: PathBuf, window: &mut Window, cx: &mut App) {
    if !cx.global::<crate::settings::Settings>().inalterm_scripts {
        return;
    }
    let lang = crate::i18n::active().code().to_string();
    let theme = crate::settings::theme_override();
    let handle = window.window_handle();
    cx.spawn(async move |cx| {
        let result = cx.background_spawn(async move { run(&path, &lang, theme) }).await;
        if let Err(error) = result {
            let message = match error {
                LaunchError::Incompatible => t!("Requires a compatible inalterm version").to_string(),
                LaunchError::Unsafe => t!("For your safety, this script must be opened using Windows' normal file commands.").to_string(),
                LaunchError::Start(error) => error.to_string(),
            };
            let _ = handle.update(cx, |_, window, cx| crate::prompt::notice(t!("Could not start the script in inalterm"), message, window, cx));
        }
    }).detach();
}

#[cfg(test)]
mod tests {
    use super::{CAPABILITY, is_batch, is_script, safe_local_script, script_args, should_try_default};
    use std::ffi::OsString;
    use std::path::Path;

    #[test]
    fn only_batch_files_use_default_launch() {
        for file in ["a.cmd", "a.BAT"] {
            assert!(is_batch(Path::new(file)));
            assert!(is_script(Path::new(file)));
        }
        for file in ["a.PS1", "a.sh"] {
            assert!(!is_batch(Path::new(file)));
            assert!(is_script(Path::new(file)));
        }
        for file in ["a.exe", "a.psm1", "a.sh.txt", "a"] {
            assert!(!is_script(Path::new(file)));
        }
    }

    #[test]
    fn custom_rules_take_priority() {
        assert!(should_try_default(Path::new("run.cmd"), false));
        assert!(!should_try_default(Path::new("run.cmd"), true));
        assert!(!should_try_default(Path::new("run.ps1"), false));
    }

    #[test]
    fn script_path_stays_one_argument() {
        let path = Path::new(r"C:\test & spaces\%PATH%!.cmd");
        assert_eq!(script_args(path, "ru-RU", crate::settings::ThemePref::Black), ["--theme", "black", "--lang", "ru-RU", "--script", path.to_str().unwrap()].map(OsString::from));
    }

    #[test]
    fn remote_and_relative_paths_are_not_safe() {
        assert!(!safe_local_script(Path::new(r"\\server\share\run.cmd")));
        assert!(!safe_local_script(Path::new("run.cmd")));
    }

    #[test]
    fn old_or_unadvertised_install_does_not_support_scripts() {
        let old: crate::addons::Installed = serde_json::from_str(r#"{"version":"0.1.9","exe":"inalterm.exe"}"#).unwrap();
        let compatible: crate::addons::Installed = serde_json::from_str(r#"{"version":"0.2.0","exe":"inalterm.exe","capabilities":["script-launch"]}"#).unwrap();
        let other: crate::addons::Installed = serde_json::from_str(r#"{"version":"0.2.1","exe":"inalterm.exe","capabilities":["other"]}"#).unwrap();
        assert!(!old.supports(CAPABILITY));
        assert!(compatible.supports(CAPABILITY));
        assert!(!other.supports(CAPABILITY));
        assert!(!crate::settings::Settings::default().inalterm_scripts);
    }
}
