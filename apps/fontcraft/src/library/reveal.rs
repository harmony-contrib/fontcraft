//! Showing a font file in the system's file manager with the file selected.

use std::path::Path;
#[cfg(not(target_env = "ohos"))]
use std::process::Command;

/// Shows a file in the system's file manager. The library holds one so tests can stand in for the
/// real file manager.
pub trait Revealer: Send + Sync {
    /// Opens the file manager on the folder of `path` with the file selected.
    fn reveal(&self, path: &Path);
}

/// The system's file manager.
pub struct SystemRevealer;

impl Revealer for SystemRevealer {
    fn reveal(&self, path: &Path) {
        reveal_with_system(path);
    }
}

#[cfg(target_os = "macos")]
fn reveal_with_system(path: &Path) {
    let _ = Command::new("/usr/bin/open").arg("-R").arg(path).spawn();
}

#[cfg(windows)]
fn reveal_with_system(path: &Path) {
    use std::os::windows::process::CommandExt;
    let root = std::env::var_os("SystemRoot").or_else(|| std::env::var_os("WINDIR")).unwrap_or_else(|| "C:\\Windows".into());
    let explorer = Path::new(&root).join("explorer.exe");
    let roots: Vec<std::path::PathBuf> = ["SystemRoot", "WINDIR"].iter().filter_map(std::env::var_os).map(Into::into).collect();
    let _ = Command::new(explorer).raw_arg(explorer_argument(path, &roots)).spawn();
}

/// What Explorer is given to show `path`, for a system whose Windows folders are `roots`:
/// `/select,"path"`, which opens its folder with the file selected. Windows shows its own Fonts
/// folder as a list of font families, where no file can be selected, and Explorer opens the
/// Desktop instead; a file there opens that folder alone. Explorer reads the whole argument as
/// one and wants backslashes.
#[cfg(windows)]
fn explorer_argument(path: &Path, roots: &[std::path::PathBuf]) -> String {
    let text = |path: &Path| path.to_string_lossy().replace('/', "\\");
    let folder = path.parent().map(text).unwrap_or_default();
    let system_fonts = roots.iter().any(|root| text(&root.join("Fonts")).trim_end_matches('\\').eq_ignore_ascii_case(folder.trim_end_matches('\\')));
    if system_fonts { format!("\"{folder}\"") } else { format!("/select,\"{}\"", text(path)) }
}

#[cfg(all(unix, not(target_os = "macos"), not(target_env = "ohos")))]
fn reveal_with_system(path: &Path) {
    use std::process::Stdio;
    // The freedesktop file manager interface selects the file in Files, Dolphin, Nemo, Thunar
    // and others.
    let shown = Command::new("dbus-send")
        .args([
            "--session",
            "--print-reply",
            "--dest=org.freedesktop.FileManager1",
            "--type=method_call",
            "/org/freedesktop/FileManager1",
            "org.freedesktop.FileManager1.ShowItems",
        ])
        .arg(format!("array:string:{}", file_uri(path)))
        .arg("string:")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success());
    if !shown && let Some(folder) = path.parent() {
        let _ = Command::new("xdg-open").arg(folder).spawn();
    }
}

/// `path` as a `file://` URI, with the bytes outside the unreserved set percent-encoded.
#[cfg(all(unix, not(target_os = "macos"), not(target_env = "ohos")))]
fn file_uri(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut uri = String::from("file://");
    for &byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    uri
}

/// On HarmonyOS, sandboxed apps do not spawn desktop `dbus-send` or `xdg-open` processes;
/// embedders may supply a custom [`Revealer`] via [`crate::Services`].
#[cfg(target_env = "ohos")]
fn reveal_with_system(_path: &Path) {}

#[cfg(all(test, unix, not(target_os = "macos"), not(target_env = "ohos")))]
mod tests {
    use super::*;

    #[test]
    fn a_path_with_spaces_and_non_ascii_letters_becomes_a_valid_uri() {
        assert_eq!(file_uri(Path::new("/fonts/My Font/é.ttf")), "file:///fonts/My%20Font/%C3%A9.ttf");
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn a_system_font_opens_the_fonts_folder_and_any_other_file_is_selected_in_its_folder() {
        let roots = [PathBuf::from("C:\\Windows")];
        let system = explorer_argument(Path::new("c:/windows/fonts/arial.ttf"), &roots);
        assert!(!system.starts_with("/select"), "no file can be selected in the system's Fonts folder: {system}");
        assert!(system.to_lowercase().contains("windows\\fonts"), "the Fonts folder opens: {system}");

        let user = explorer_argument(Path::new("C:\\Users\\me\\AppData\\Local\\Microsoft\\Windows\\Fonts\\My.ttf"), &roots);
        assert!(user.starts_with("/select,") && user.ends_with("My.ttf\""), "the user's own fonts folder selects the file: {user}");
        let nested = explorer_argument(Path::new("C:\\Windows\\Fonts\\Extra\\My.ttf"), &roots);
        assert!(nested.starts_with("/select,"), "a folder inside Fonts is an ordinary folder: {nested}");
    }
}
