//! Persistent IPC client: one connection, many requests, plus server pushes
//! after `Subscribe`. The GUI uses this; the CLI's one-shot `server::request`
//! stays for simple commands.

use std::io::{BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;

use crate::ipc::{
    MAX_FRAME_BYTES, PROTOCOL_VERSION, PushFrame, Request, RequestFrame, ResponseFrame, ServerFrame,
};
use crate::server::ClientError;

/// One control connection to the daemon. Responses are matched to requests
/// by sequence number; pushes are delivered between responses and can be
/// read with [`Client::next_push`].
pub struct Client {
    write: UnixStream,
    read: BufReader<UnixStream>,
    seq: u64,
}

impl Client {
    /// Connects to the daemon's default control socket.
    pub fn connect() -> Result<Self, ClientError> {
        Self::connect_at(&crate::server::socket_path())
    }

    pub fn connect_at(path: &Path) -> Result<Self, ClientError> {
        let write = UnixStream::connect(path).map_err(ClientError::Connect)?;
        let read = write.try_clone().map_err(ClientError::Io)?;
        // No read timeout: pushes arrive on the server's schedule, and a
        // disconnected daemon surfaces as a closed stream.
        let _ = write.set_write_timeout(Some(crate::ipc::READ_TIMEOUT));
        Ok(Self {
            write,
            read: BufReader::with_capacity(MAX_FRAME_BYTES + 1, read),
            seq: 0,
        })
    }

    /// Sends one request and waits for its response, skipping any pushes
    /// that arrive in between.
    pub fn request(&mut self, request: Request) -> Result<ResponseFrame, ClientError> {
        self.seq += 1;
        let frame = RequestFrame {
            version: PROTOCOL_VERSION,
            seq: self.seq,
            request,
        };
        let mut raw = serde_json::to_vec(&frame).map_err(|_| ClientError::Malformed)?;
        raw.push(b'\n');
        self.write.write_all(&raw).map_err(ClientError::Io)?;
        loop {
            match self.next_frame()? {
                ServerFrame::Response(response) if response.seq == self.seq => {
                    return Ok(*response);
                }
                // A response with an unknown seq cannot happen on this
                // connection; skip it rather than wedge the client.
                ServerFrame::Response(_) | ServerFrame::Push(_) => continue,
            }
        }
    }

    /// Reads the next frame of any kind.
    pub fn next_frame(&mut self) -> Result<ServerFrame, ClientError> {
        let mut line = Vec::with_capacity(256);
        let mut byte = [0u8; 1];
        loop {
            match self.read.read(&mut byte) {
                Ok(0) => return Err(ClientError::Closed),
                Ok(_) => {
                    if byte[0] == b'\n' {
                        break;
                    }
                    line.push(byte[0]);
                    if line.len() > MAX_FRAME_BYTES {
                        return Err(ClientError::Oversize);
                    }
                }
                Err(err)
                    if err.kind() == std::io::ErrorKind::WouldBlock
                        || err.kind() == std::io::ErrorKind::TimedOut =>
                {
                    return Err(ClientError::Timeout);
                }
                Err(err) => return Err(ClientError::Io(err)),
            }
        }
        serde_json::from_slice(&line).map_err(|_| ClientError::Malformed)
    }

    /// Reads frames until a push arrives (responses are skipped — use
    /// [`Client::request`] for control traffic).
    pub fn next_push(&mut self) -> Result<PushFrame, ClientError> {
        loop {
            if let ServerFrame::Push(push) = self.next_frame()? {
                return Ok(push);
            }
        }
    }
}
