use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::Path;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct SocketFileIdentity {
    dev: u64,
    ino: u64,
}

pub(crate) fn prepare_socket_path(
    path: &Path,
    busy_message: impl FnOnce(&Path) -> String,
) -> io::Result<()> {
    prepare_socket_path_with_probe(path, busy_message, |path| {
        UnixStream::connect(path).map(drop)
    })
}

fn prepare_socket_path_with_probe(
    path: &Path,
    busy_message: impl FnOnce(&Path) -> String,
    probe: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }

    if !path.exists() {
        return Ok(());
    }

    match probe(path) {
        Ok(()) => {
            return Err(io::Error::new(io::ErrorKind::AddrInUse, busy_message(path)));
        }
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound
            ) => {}
        Err(err) => {
            return Err(io::Error::new(
                err.kind(),
                format!(
                    "could not verify that the socket at {} is stale: {err}",
                    path.display()
                ),
            ));
        }
    }

    if let Err(err) = fs::remove_file(path) {
        if err.kind() != io::ErrorKind::NotFound {
            return Err(err);
        }
    }

    Ok(())
}

pub(crate) fn socket_file_identity(path: &Path) -> io::Result<SocketFileIdentity> {
    let metadata = fs::metadata(path)?;
    Ok(SocketFileIdentity {
        dev: metadata.dev(),
        ino: metadata.ino(),
    })
}

pub(crate) fn remove_socket_file_if_owned(
    path: &Path,
    identity: SocketFileIdentity,
) -> io::Result<()> {
    let current = match socket_file_identity(path) {
        Ok(current) => current,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    };

    if current != identity {
        return Ok(());
    }

    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

pub(crate) fn restrict_socket_permissions(path: &Path, mode: u32) -> io::Result<()> {
    let mut permissions = fs::metadata(path)?.permissions();
    permissions.set_mode(mode);
    fs::set_permissions(path, permissions)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    #[test]
    fn timed_out_probe_keeps_live_named_session_sockets() {
        let dir = Path::new("/tmp").join(format!("herdr-probe-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();

        for socket_name in ["herdr.sock", "herdr-client.sock"] {
            let path = dir.join(socket_name);
            let listener = UnixListener::bind(&path).unwrap();
            let identity = socket_file_identity(&path).unwrap();

            // The listener won't accept until after the startup probe returns.
            // Inject the connect timeout so the test doesn't depend on the backlog.
            let result = prepare_socket_path_with_probe(
                &path,
                |path| format!("socket busy at {}", path.display()),
                |_| Err(io::ErrorKind::TimedOut.into()),
            );
            assert_eq!(
                result.as_ref().err().map(io::Error::kind),
                Some(io::ErrorKind::TimedOut),
                "{socket_name} timeout must prevent socket removal"
            );
            assert!(result.unwrap_err().to_string().contains(socket_name));
            assert_eq!(socket_file_identity(&path).unwrap(), identity);
            let client = UnixStream::connect(&path).unwrap();
            listener.accept().unwrap();

            drop(client);
            drop(listener);
            // Test stale socket cleanup independently of listener teardown timing.
            prepare_socket_path_with_probe(
                &path,
                |_| String::new(),
                |_| Err(io::ErrorKind::ConnectionRefused.into()),
            )
            .unwrap();
            assert!(!path.exists());
            let _retry = UnixListener::bind(&path).unwrap();
        }

        fs::remove_dir_all(dir).unwrap();
    }
}
