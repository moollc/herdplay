//! Process identity for the detection worker when job control changes the foreground group.

pub(crate) fn process_start_token(pid: u32) -> Option<u64> {
    process_job(pid).map(|job| job.start_token)
}

pub(crate) fn live_pane_process_group(shell_pid: u32, pid: u32, start_token: u64) -> Option<u32> {
    let job = process_job(pid)?;
    let shell = process_job(shell_pid)?;
    (job.alive && job.start_token == start_token && job.terminal_session == shell.terminal_session)
        .then_some(job.group)
        .filter(|&group| group > 0)
}

struct Job {
    alive: bool,
    start_token: u64,
    terminal_session: u32,
    group: u32,
}

#[cfg(target_os = "linux")]
fn process_job(pid: u32) -> Option<Job> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rest = stat.get(stat.rfind(')')? + 2..)?;
    let fields: Vec<_> = rest.split_whitespace().collect();
    Some(Job {
        alive: !matches!(*fields.first()?, "Z" | "X"),
        group: fields.get(2)?.parse().ok()?,
        terminal_session: fields.get(3)?.parse().ok()?,
        start_token: fields.get(19)?.parse().ok()?,
    })
}

#[cfg(target_os = "macos")]
fn process_job(pid: u32) -> Option<Job> {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::zeroed();
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: proc_pidinfo writes at most size bytes to the supplied buffer,
    // and success is checked before reading the initialized proc_bsdinfo.
    let bytes = unsafe {
        libc::proc_pidinfo(
            pid as libc::c_int,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if bytes != size {
        return None;
    }
    // SAFETY: proc_pidinfo reported a complete proc_bsdinfo.
    let info = unsafe { info.assume_init() };
    Some(Job {
        alive: info.pbi_status != libc::SZOMB,
        group: info.pbi_pgid,
        terminal_session: info.e_tdev,
        start_token: info
            .pbi_start_tvsec
            .saturating_mul(1_000_000)
            .saturating_add(info.pbi_start_tvusec),
    })
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn process_job(_pid: u32) -> Option<Job> {
    None
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
mod tests {
    use super::*;
    use std::os::unix::process::CommandExt;

    #[test]
    fn a_live_process_is_checked_against_its_own_start_token() {
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = child.id();
        let shell = std::process::id();
        let start = process_start_token(pid).unwrap();
        assert_eq!(live_pane_process_group(shell, pid, start), Some(pid));
        assert_eq!(
            live_pane_process_group(shell, pid, start.wrapping_add(1)),
            None
        );
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(live_pane_process_group(shell, pid, start), None);
    }
}
