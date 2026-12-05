use std::{
    os::fd::RawFd,
    path::PathBuf,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use super::{
    clipboard_process, ClipboardCommand, ClipboardImage, ForegroundJob, ForegroundProcess, Signal,
};

pub fn raise_server_nofile_limit() {}

/// Collect the foreground terminal job for a given child PID.
pub fn foreground_job(child_pid: u32) -> Option<ForegroundJob> {
    let tpgid = foreground_process_group_id(child_pid)?;
    let mut processes = Vec::new();

    for entry in std::fs::read_dir("/proc").ok()? {
        let entry = entry.ok()?;
        let file_name = entry.file_name();
        let pid_str = file_name.to_str()?;
        if !pid_str.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }

        let pid: u32 = match pid_str.parse() {
            Ok(pid) => pid,
            Err(_) => continue,
        };

        let Some((pgrp, name)) = process_pgrp_and_comm(pid) else {
            continue;
        };
        if pgrp as u32 != tpgid {
            continue;
        }

        let argv = process_argv(pid);
        processes.push(ForegroundProcess {
            pid,
            name,
            argv0: None,
            cmdline: argv.as_ref().map(|parts| parts.join(" ")),
            argv,
        });
    }

    if processes.is_empty() {
        return None;
    }

    Some(ForegroundJob {
        process_group_id: tpgid,
        processes,
    })
}

pub fn foreground_group_leader_job(process_group_id: u32) -> Option<ForegroundJob> {
    let (pgrp, name) = process_pgrp_and_comm(process_group_id)?;
    if pgrp as u32 != process_group_id {
        return None;
    }

    let argv = process_argv(process_group_id);
    Some(ForegroundJob {
        process_group_id,
        processes: vec![ForegroundProcess {
            pid: process_group_id,
            name,
            argv0: None,
            cmdline: argv.as_ref().map(|parts| parts.join(" ")),
            argv,
        }],
    })
}

pub fn foreground_process_group_id(child_pid: u32) -> Option<u32> {
    // /proc/<pid>/stat format: "pid (comm) state ppid pgrp session tty_nr tpgid ..."
    // The (comm) field can contain spaces and parens, so we find the last ')' first.
    let stat = std::fs::read_to_string(format!("/proc/{child_pid}/stat")).ok()?;
    let rest = stat.get(stat.rfind(')')? + 2..)?;
    let fields: Vec<&str> = rest.split_whitespace().collect();
    // After (comm): state(0) ppid(1) pgrp(2) session(3) tty_nr(4) tpgid(5)
    let tpgid: i32 = fields.get(5)?.parse().ok()?;
    (tpgid > 0).then_some(tpgid as u32)
}

pub fn foreground_process_group_id_for_tty_fd(fd: RawFd) -> Option<u32> {
    let pgid = unsafe { libc::tcgetpgrp(fd) };
    (pgid > 0).then_some(pgid as u32)
}

fn process_pgrp_and_comm(pid: u32) -> Option<(i32, String)> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let close = stat.rfind(')')?;
    let comm = stat.get(1 + stat.find('(')?..close)?.to_string();
    let rest = stat.get(close + 2..)?;
    let fields: Vec<&str> = rest.split_whitespace().collect();
    let pgrp: i32 = fields.get(2)?.parse().ok()?;
    Some((pgrp, comm))
}

/// One variable of a same-user process's environment, from `/proc/<pid>/environ`.
pub fn process_env_var(pid: u32, name: &str) -> Option<String> {
    let bytes = std::fs::read(format!("/proc/{pid}/environ")).ok()?;
    let prefix = format!("{name}=");
    bytes
        .split(|&b| b == 0)
        .filter_map(|entry| std::str::from_utf8(entry).ok())
        .find_map(|entry| entry.strip_prefix(prefix.as_str()).map(str::to_string))
}

fn process_argv(pid: u32) -> Option<Vec<String>> {
    let bytes = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    if bytes.is_empty() {
        return None;
    }
    let parts: Vec<String> = bytes
        .split(|&b| b == 0)
        .filter(|part| !part.is_empty())
        .map(|part| String::from_utf8_lossy(part).into_owned())
        .collect();
    (!parts.is_empty()).then_some(parts)
}

pub(crate) fn process_open_paths(pid: u32) -> Vec<PathBuf> {
    std::fs::read_dir(format!("/proc/{pid}/fd"))
        .into_iter()
        .flatten()
        .filter_map(|entry| std::fs::read_link(entry.ok()?.path()).ok())
        .collect()
}

/// Get the current working directory of a process.
/// Uses /proc/<pid>/cwd symlink.
pub fn process_cwd(pid: u32) -> Option<PathBuf> {
    if pid == 0 {
        return None;
    }
    std::fs::read_link(format!("/proc/{pid}/cwd")).ok()
}

pub fn session_processes(child_pid: u32) -> Vec<u32> {
    let Some(session_id) = process_session_id(child_pid) else {
        return Vec::new();
    };

    let mut pids = Vec::new();
    for entry in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let file_name = entry.file_name();
        let Some(pid_str) = file_name.to_str() else {
            continue;
        };
        if !pid_str.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }

        let Ok(pid) = pid_str.parse::<u32>() else {
            continue;
        };
        if process_session_id(pid) == Some(session_id) {
            pids.push(pid);
        }
    }
    pids
}

pub fn signal_processes(pids: &[u32], signal: Signal) {
    let sig = match signal {
        Signal::Hangup => libc::SIGHUP,
        Signal::Terminate => libc::SIGTERM,
        Signal::Kill => libc::SIGKILL,
    };

    for &pid in pids {
        if pid == 0 {
            continue;
        }
        unsafe {
            libc::kill(pid as i32, sig);
        }
    }
}

pub fn process_exists(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let result = unsafe { libc::kill(pid as i32, 0) };
    if result == 0 {
        true
    } else {
        std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
}

const CLIPBOARD_TIMEOUT: Duration = Duration::from_secs(5);

pub fn write_clipboard(bytes: &[u8]) -> bool {
    let deadline = Instant::now() + CLIPBOARD_TIMEOUT;
    for command in clipboard_commands() {
        let mut helper = Command::new(command.program);
        helper.args(command.args);
        if clipboard_process::write(helper, bytes, deadline).is_ok() {
            return true;
        }
    }
    false
}

pub fn open_url(url: &str) -> std::io::Result<()> {
    Command::new("xdg-open")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(())
}

pub(crate) fn open_file(path: &std::path::Path) -> std::io::Result<()> {
    super::dispatch_file_opener("xdg-open", path, |mut command| command.spawn().map(|_| ()))
}

pub fn read_clipboard_image() -> Option<ClipboardImage> {
    read_clipboard_image_with(
        std::env::var_os("WAYLAND_DISPLAY").is_some(),
        std::env::var_os("DISPLAY").is_some(),
        Instant::now() + CLIPBOARD_TIMEOUT,
        |program| Command::new(program),
    )
}

fn read_clipboard_image_with(
    wayland: bool,
    x11: bool,
    deadline: Instant,
    mut command: impl FnMut(&str) -> Command,
) -> Option<ClipboardImage> {
    for (mime, extension) in [
        ("image/png", "png"),
        ("image/jpeg", "jpg"),
        ("image/jpg", "jpg"),
        ("image/gif", "gif"),
        ("image/webp", "webp"),
        ("image/bmp", "bmp"),
    ] {
        for (available, program, args) in [
            (wayland, "wl-paste", &["--type", mime][..]),
            (
                x11,
                "xclip",
                &["-selection", "clipboard", "-t", mime, "-o"][..],
            ),
        ] {
            if !available {
                continue;
            }
            let mut helper = command(program);
            helper.args(args);
            if let Some(bytes) = read_clipboard_image_with_spawned_command(
                helper,
                crate::protocol::MAX_CLIPBOARD_IMAGE_PAYLOAD,
                deadline,
            )
            .and_then(|bytes| transcode_image_to_png(&bytes, extension))
            {
                return Some(ClipboardImage {
                    bytes,
                    extension: "png",
                });
            }
        }
    }

    None
}

pub fn clipboard_image_read_support_hint() -> Option<&'static str> {
    let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
    let x11 = std::env::var_os("DISPLAY").is_some();

    if !wayland && !x11 {
        return None;
    }

    let missing_wayland = wayland && !command_in_path("wl-paste");
    let missing_x11 = x11 && !command_in_path("xclip");

    if !missing_wayland && !missing_x11 {
        return None;
    }

    match (missing_wayland, missing_x11) {
        (true, true) => Some("install wl-clipboard or xclip for clipboard image paste"),
        (true, false) => Some("install wl-clipboard for clipboard image paste"),
        (false, true) => Some("install xclip for clipboard image paste"),
        (false, false) => None,
    }
}

/// Show a native desktop notification through libnotify's command-line helper.
pub fn show_desktop_notification(title: &str, body: Option<&str>) -> std::io::Result<bool> {
    show_desktop_notification_with_command(title, body, |program| Command::new(program))
}

fn show_desktop_notification_with_command(
    title: &str,
    body: Option<&str>,
    mut command: impl FnMut(&str) -> Command,
) -> std::io::Result<bool> {
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return Ok(false);
    }

    let mut cmd = command("notify-send");
    cmd.arg("--").arg(title);
    if let Some(body) = body.filter(|body| !body.is_empty()) {
        cmd.arg(body);
    }
    run_notification_command(cmd)
}

fn run_notification_command(mut command: Command) -> std::io::Result<bool> {
    let status = match command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
    {
        Ok(status) => status,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err),
    };

    Ok(status.success())
}

fn transcode_image_to_png(bytes: &[u8], extension: &str) -> Option<Vec<u8>> {
    if extension.eq_ignore_ascii_case("png") {
        return Some(bytes.to_vec());
    }

    use image::ImageEncoder as _;

    let dynamic = image::load_from_memory(bytes).ok()?;
    let rgba = dynamic.to_rgba8();
    let mut out = Vec::new();
    let encoder = image::codecs::png::PngEncoder::new(&mut out);
    encoder
        .write_image(
            &rgba,
            rgba.width(),
            rgba.height(),
            image::ExtendedColorType::Rgba8,
        )
        .ok()?;
    if out.len() > crate::protocol::MAX_CLIPBOARD_IMAGE_PAYLOAD {
        return None;
    }
    Some(out)
}

fn command_in_path(program: &str) -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path).any(|dir| {
        let candidate = dir.join(program);
        candidate.is_file()
    })
}

fn read_clipboard_image_with_spawned_command(
    command: Command,
    max_bytes: usize,
    deadline: Instant,
) -> Option<Vec<u8>> {
    let bytes = clipboard_process::read(command, max_bytes, deadline).ok()?;
    (!bytes.is_empty()).then_some(bytes)
}

fn clipboard_commands() -> Vec<ClipboardCommand> {
    let mut commands = Vec::new();

    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        commands.push(ClipboardCommand {
            program: "wl-copy",
            args: &["--type", "text/plain;charset=utf-8"],
        });
    }

    if std::env::var_os("DISPLAY").is_some() {
        commands.push(ClipboardCommand {
            program: "xclip",
            args: &["-selection", "clipboard", "-in"],
        });
        commands.push(ClipboardCommand {
            program: "xsel",
            args: &["--clipboard", "--input"],
        });
    }

    commands
}

fn process_session_id(pid: u32) -> Option<i32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rest = stat.get(stat.rfind(')')? + 2..)?;
    let fields: Vec<&str> = rest.split_whitespace().collect();
    fields.get(3)?.parse().ok()
}

pub(crate) fn unix_peer_pid(stream: &std::os::unix::net::UnixStream) -> Option<u32> {
    use std::os::fd::AsRawFd;
    let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of_val(&cred) as libc::socklen_t;
    // SAFETY: cred and len are writable buffers of the sizes supplied to getsockopt.
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            &mut cred as *mut _ as *mut libc::c_void,
            &mut len,
        )
    };
    (result == 0 && len as usize == std::mem::size_of_val(&cred) && cred.pid > 0)
        .then_some(cred.pid as u32)
}

pub(crate) fn parent_process_id(pid: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let fields = stat.get(stat.rfind(')')? + 2..)?;
    fields.split_whitespace().nth(1)?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::{Mutex, OnceLock};

    fn env_lock() -> &'static Mutex<()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
    }

    #[test]
    fn clipboard_commands_prefer_wayland_when_available() {
        let _guard = env_lock().lock().unwrap();
        unsafe {
            std::env::set_var("WAYLAND_DISPLAY", "wayland-0");
            std::env::remove_var("DISPLAY");
        }
        let commands = clipboard_commands();
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].program, "wl-copy");
    }

    #[test]
    fn clipboard_image_hint_reports_missing_linux_tools() {
        let _guard = env_lock().lock().unwrap();
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let temp =
            std::env::temp_dir().join(format!("herdr-path-test-{}-{unique}", std::process::id(),));
        std::fs::create_dir_all(&temp).expect("create temp path");

        let fake_xclip = temp.join("xclip");
        std::fs::write(&fake_xclip, "#!/bin/sh\nexit 0\n").expect("write fake xclip");
        std::fs::set_permissions(&fake_xclip, std::fs::Permissions::from_mode(0o755))
            .expect("chmod fake xclip");

        // PATH is process-wide: every test in this binary spawns through it,
        // so it has to go back exactly as it was or everything scheduled after
        // this test loses `git` and the rest of the machine.
        let original_path = std::env::var_os("PATH");
        unsafe {
            std::env::set_var("PATH", &temp);
            std::env::set_var("WAYLAND_DISPLAY", "wayland-0");
            std::env::set_var("DISPLAY", ":0");
        }

        let hint = clipboard_image_read_support_hint();

        unsafe {
            match original_path {
                Some(path) => std::env::set_var("PATH", path),
                None => std::env::remove_var("PATH"),
            }
        }

        assert_eq!(hint, Some("install wl-clipboard for clipboard image paste"));

        let _ = std::fs::remove_dir_all(&temp);
    }

    #[test]
    fn clipboard_commands_include_x11_fallbacks() {
        let _guard = env_lock().lock().unwrap();
        unsafe {
            std::env::remove_var("WAYLAND_DISPLAY");
            std::env::set_var("DISPLAY", ":0");
        }
        let commands = clipboard_commands();
        assert_eq!(commands.len(), 2);
        assert_eq!(commands[0].program, "xclip");
        assert_eq!(commands[1].program, "xsel");
    }

    #[test]
    fn read_clipboard_image_with_spawned_command_reads_under_limit() {
        let mut command = Command::new("sh");
        command.arg("-c").arg("printf image");

        assert_eq!(
            read_clipboard_image_with_spawned_command(
                command,
                16,
                Instant::now() + CLIPBOARD_TIMEOUT
            ),
            Some(b"image".to_vec())
        );
    }

    #[test]
    fn read_clipboard_image_with_spawned_command_rejects_over_limit() {
        let mut command = Command::new("sh");
        command.arg("-c").arg("printf oversized");

        assert_eq!(
            read_clipboard_image_with_spawned_command(
                command,
                4,
                Instant::now() + CLIPBOARD_TIMEOUT
            ),
            None
        );
    }

    #[test]
    fn clipboard_image_falls_back_to_x11_after_failed_wayland_helper() {
        let mut attempted = Vec::new();
        let image =
            read_clipboard_image_with(true, true, Instant::now() + CLIPBOARD_TIMEOUT, |program| {
                attempted.push(program.to_owned());
                let mut command = Command::new("/bin/sh");
                command.args([
                    "-c",
                    if program == "wl-paste" {
                        "exit 1"
                    } else {
                        "printf image"
                    },
                ]);
                command
            })
            .unwrap();

        assert_eq!(attempted, ["wl-paste", "xclip"]);
        assert_eq!(image.bytes, b"image");
        assert_eq!(image.extension, "png");
    }

    #[test]
    fn transcode_image_to_png_keeps_png_bytes() {
        let mut out = Vec::new();
        {
            use image::ImageEncoder as _;
            let encoder = image::codecs::png::PngEncoder::new(&mut out);
            encoder
                .write_image(&[255, 0, 0, 255], 1, 1, image::ExtendedColorType::Rgba8)
                .expect("encode png");
        }

        let transcoded = transcode_image_to_png(&out, "png").expect("transcode png");
        assert_eq!(transcoded, out);
    }

    #[test]
    fn transcode_image_to_png_converts_jpeg_bytes() {
        let mut jpeg = Vec::new();
        {
            use image::ImageEncoder as _;
            let encoder = image::codecs::jpeg::JpegEncoder::new(&mut jpeg);
            encoder
                .write_image(&[255, 0, 0], 1, 1, image::ExtendedColorType::Rgb8)
                .expect("encode jpeg");
        }

        let transcoded = transcode_image_to_png(&jpeg, "jpg").expect("transcode jpg");
        assert!(transcoded.starts_with(b"\x89PNG\r\n\x1a\n"));
    }

    #[test]
    fn desktop_notification_separates_option_like_titles() {
        let _guard = env_lock().lock().unwrap();
        unsafe {
            std::env::remove_var("WAYLAND_DISPLAY");
            std::env::set_var("DISPLAY", ":0");
        }

        let path =
            std::env::temp_dir().join(format!("herdr-notify-send-args-{}", std::process::id()));
        let script = "printf '%s\\n' \"$@\" > \"$HERDR_NOTIFY_ARGS\"";
        let shown = show_desktop_notification_with_command("-danger", Some("body"), |_| {
            let mut cmd = Command::new("sh");
            cmd.arg("-c")
                .arg(script)
                .arg("notify-send")
                .env("HERDR_NOTIFY_ARGS", &path);
            cmd
        })
        .expect("notification command should run");

        assert!(shown);
        let args = std::fs::read_to_string(&path).expect("args file");
        let _ = std::fs::remove_file(&path);
        assert_eq!(args, "--\n-danger\nbody\n");
    }
}
