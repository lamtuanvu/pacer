//! Stdio-to-Unix-socket relay (`src/session/host.ts:44-61`).
use std::{io, path::Path};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::UnixStream,
};

/// Connects to `path` and pipes stdin/stdout until the socket closes, returning exit code 0.
pub async fn pipe_session(path: &Path) -> io::Result<i32> {
    pipe_streams(path, tokio::io::stdin(), tokio::io::stdout()).await
}

/// Validates `path` (absolute, no NUL bytes), connects over Unix stream socket, and relays `input` <-> socket <-> `output`.
pub async fn pipe_streams<R, W>(path: &Path, mut input: R, mut output: W) -> io::Result<i32>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin,
{
    if !valid_socket_path(path) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid session socket path",
        ));
    }

    let stream = UnixStream::connect(path).await?;
    let (mut sock_r, mut sock_w) = stream.into_split();

    let writer_task = tokio::spawn(async move {
        let mut buf = [0u8; 8192];
        loop {
            match input.read(&mut buf).await {
                Ok(0) => {
                    let _ = sock_w.shutdown().await;
                    break;
                }
                Ok(n) => {
                    if sock_w.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                    let _ = sock_w.flush().await;
                }
                Err(_) => break,
            }
        }
    });

    let mut out_buf = [0u8; 8192];
    loop {
        match sock_r.read(&mut out_buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if output.write_all(&out_buf[..n]).await.is_err() {
                    break;
                }
                if output.flush().await.is_err() {
                    break;
                }
            }
        }
    }

    writer_task.abort();
    Ok(0)
}

fn valid_socket_path(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let bytes = path.as_os_str().as_bytes();
        bytes.starts_with(b"/") && !bytes.contains(&0)
    }
    #[cfg(not(unix))]
    {
        let text = path.to_string_lossy();
        text.starts_with('/') && !text.contains('\0')
    }
}
