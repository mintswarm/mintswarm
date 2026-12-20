//! The frames between the read tools' clients, `msw-vcs` and `msw-tracker`, and the per-attempt
//! server, over the tool directory's Unix socket: one request, then one reply, on each
//! connection.
//!
//! A request is the element count, then each element as its length and its bytes: the first
//! element is the tool's name, the rest are its arguments. A reply is the exit code as one byte,
//! then stdout and stderr, each as its length and its bytes. Counts and lengths are big-endian:
//! `u32` in a request, `u64` in a reply.
//!
//! The lengths end a request, not the end of the client's input: the client keeps its side of
//! the connection open until it has the reply, and the server may answer and close first.
//!
//! [`client_main`] is the whole of each client binary: it finds the socket next to its own
//! executable, sends its arguments as given, writes the reply's stdout and stderr and exits with
//! its code. It reads no environment variable.

use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStringExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::ExitCode;

use super::SOCKET;

/// A read tool the server answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tool {
    /// `msw-vcs`.
    Vcs,
    /// `msw-tracker`.
    Tracker,
}

impl Tool {
    /// Every tool, in the order of [`super::CLIENTS`].
    pub const ALL: [Tool; 2] = [Tool::Vcs, Tool::Tracker];

    /// The tool's name: its client's file name and the first element of its requests.
    pub const fn name(self) -> &'static str {
        match self {
            Tool::Vcs => "msw-vcs",
            Tool::Tracker => "msw-tracker",
        }
    }

    /// The tool named `name`.
    pub fn named(name: &[u8]) -> Option<Tool> {
        Tool::ALL
            .into_iter()
            .find(|tool| tool.name().as_bytes() == name)
    }

    /// The stderr line of a client that cannot reach the server.
    fn unreachable(self) -> &'static [u8] {
        match self {
            Tool::Vcs => b"msw-vcs: vcs failure\n",
            Tool::Tracker => b"msw-tracker: unexpected failure\n",
        }
    }
}

/// The largest request the server reads, its count and lengths included.
pub const MAX_REQUEST: usize = 1 << 20;

/// What a call returns.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reply {
    /// The exit code.
    pub exit: u8,
    /// The bytes for stdout.
    pub stdout: Vec<u8>,
    /// The bytes for stderr.
    pub stderr: Vec<u8>,
}

fn too_large() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "the request is too large")
}

/// The size of the request frame of `tool` and `argv`.
fn request_size(tool: Tool, argv: &[Vec<u8>]) -> usize {
    4 + 4 + tool.name().len() + argv.iter().map(|arg| 4 + arg.len()).sum::<usize>()
}

/// Write the request frame of `tool` and `argv`; a frame over [`MAX_REQUEST`] is refused
/// unwritten.
pub fn write_request(to: &mut impl Write, tool: Tool, argv: &[Vec<u8>]) -> io::Result<()> {
    if request_size(tool, argv) > MAX_REQUEST {
        return Err(too_large());
    }
    let length = |n: usize| u32::try_from(n).map_err(|_| too_large());
    let mut frame = Vec::with_capacity(request_size(tool, argv));
    frame.extend(length(argv.len() + 1)?.to_be_bytes());
    let name = tool.name().as_bytes();
    for arg in std::iter::once(name).chain(argv.iter().map(Vec::as_slice)) {
        frame.extend(length(arg.len())?.to_be_bytes());
        frame.extend_from_slice(arg);
    }
    to.write_all(&frame)?;
    to.flush()
}

/// Read a request frame, its tool and arguments; a truncated frame, one over [`MAX_REQUEST`],
/// an empty one or one whose first element names no tool is an error.
pub fn read_request(from: &mut impl Read) -> io::Result<(Tool, Vec<Vec<u8>>)> {
    let mut size = 4;
    let count = read_u32(from)?;
    let mut argv = Vec::new();
    for _ in 0..count {
        let length = read_u32(from)?;
        size += 4 + length;
        if size > MAX_REQUEST {
            return Err(too_large());
        }
        let mut arg = vec![0; length];
        from.read_exact(&mut arg)?;
        argv.push(arg);
    }
    if argv.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the request names no tool",
        ));
    }
    let name = argv.remove(0);
    let tool = Tool::named(&name).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "the request names an unknown tool",
        )
    })?;
    Ok((tool, argv))
}

fn read_u32(from: &mut impl Read) -> io::Result<usize> {
    let mut bytes = [0; 4];
    from.read_exact(&mut bytes)?;
    usize::try_from(u32::from_be_bytes(bytes)).map_err(|_| too_large())
}

/// Write a reply frame.
pub fn write_reply(to: &mut impl Write, reply: &Reply) -> io::Result<()> {
    to.write_all(&[reply.exit])?;
    for part in [&reply.stdout, &reply.stderr] {
        to.write_all(&(part.len() as u64).to_be_bytes())?;
        to.write_all(part)?;
    }
    to.flush()
}

/// Read a reply frame; a truncated frame is an error.
pub fn read_reply(from: &mut impl Read) -> io::Result<Reply> {
    let mut exit = [0; 1];
    from.read_exact(&mut exit)?;
    let mut part = || -> io::Result<Vec<u8>> {
        let mut length = [0; 8];
        from.read_exact(&mut length)?;
        let length = u64::from_be_bytes(length);
        let mut bytes = Vec::new();
        // read without trusting the length for an allocation
        let read = from.by_ref().take(length).read_to_end(&mut bytes)?;
        if read as u64 != length {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(bytes)
    };
    let stdout = part()?;
    let stderr = part()?;
    Ok(Reply {
        exit: exit[0],
        stdout,
        stderr,
    })
}

/// Call the server at `socket` with `tool` and `argv` and return its reply.
pub fn call(socket: &Path, tool: Tool, argv: &[Vec<u8>]) -> io::Result<Reply> {
    let mut stream = UnixStream::connect(socket)?;
    exchange(&mut stream, tool, argv)
}

/// Write the request frame of `tool` and `argv` to `stream` and read the reply, which is whole
/// also when the server has closed its side by then.
fn exchange(stream: &mut (impl Read + Write), tool: Tool, argv: &[Vec<u8>]) -> io::Result<Reply> {
    write_request(stream, tool, argv)?;
    read_reply(stream)
}

/// The client of `tool`: call the server at the socket next to the running executable with the
/// process's arguments, write the reply's stdout and stderr and exit with its code. A failure to
/// reach the server is exit 5 with the tool's failure line, and a failed write exit 1.
pub fn client_main(tool: Tool) -> ExitCode {
    let argv: Vec<Vec<u8>> = std::env::args_os()
        .skip(1)
        .map(OsStringExt::into_vec)
        .collect();
    let reply = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(SOCKET)))
        .and_then(|socket| call(&socket, tool, &argv).ok())
        .unwrap_or_else(|| Reply {
            exit: 5,
            stdout: Vec::new(),
            stderr: tool.unreachable().to_vec(),
        });
    let written = io::stdout()
        .lock()
        .write_all(&reply.stdout)
        .and_then(|()| io::stdout().lock().flush())
        .and_then(|()| io::stderr().lock().write_all(&reply.stderr));
    match written {
        Ok(()) => ExitCode::from(reply.exit),
        Err(_) => ExitCode::from(1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip_any_bytes() {
        let argv = vec![b"show".to_vec(), vec![0, 0xff, b'\n', b'"'], Vec::new()];
        for tool in Tool::ALL {
            let mut frame = Vec::new();
            write_request(&mut frame, tool, &argv).unwrap();
            assert_eq!(
                read_request(&mut frame.as_slice()).unwrap(),
                (tool, argv.clone())
            );
        }
        let mut frame = Vec::new();
        write_request(&mut frame, Tool::Tracker, &[]).unwrap();
        assert_eq!(
            read_request(&mut frame.as_slice()).unwrap(),
            (Tool::Tracker, Vec::new())
        );

        let reply = Reply {
            exit: 3,
            stdout: vec![0, 1, 2, 0xfe],
            stderr: b"msw-vcs: x\n".to_vec(),
        };
        let mut frame = Vec::new();
        write_reply(&mut frame, &reply).unwrap();
        assert_eq!(read_reply(&mut frame.as_slice()).unwrap(), reply);
    }

    #[test]
    fn truncated_and_oversized_frames_are_errors() {
        let mut frame = Vec::new();
        write_request(&mut frame, Tool::Vcs, &[b"log".to_vec()]).unwrap();
        for end in 0..frame.len() {
            assert!(read_request(&mut &frame[..end]).is_err(), "cut at {end}");
        }
        let mut frame = Vec::new();
        write_reply(&mut frame, &Reply::default()).unwrap();
        for end in 0..frame.len() {
            assert!(read_reply(&mut &frame[..end]).is_err(), "cut at {end}");
        }

        let huge = vec![vec![b'a'; MAX_REQUEST]];
        assert!(write_request(&mut Vec::new(), Tool::Vcs, &huge).is_err());
        let mut frame = 1u32.to_be_bytes().to_vec();
        frame.extend(u32::try_from(MAX_REQUEST).unwrap().to_be_bytes());
        let error = read_request(&mut frame.as_slice()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn an_empty_frame_or_an_unknown_tool_is_an_error() {
        let empty = 0u32.to_be_bytes();
        let error = read_request(&mut empty.as_slice()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        let mut frame = 1u32.to_be_bytes().to_vec();
        frame.extend(3u32.to_be_bytes());
        frame.extend(b"git");
        let error = read_request(&mut frame.as_slice()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    /// The client's end of a connection whose server answers and closes inside the client's
    /// `flush`, so always before the client reads.
    struct ClosedFirst {
        client: UnixStream,
        server: Option<UnixStream>,
        reply: Vec<u8>,
    }

    impl Read for ClosedFirst {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.client.read(buf)
        }
    }

    impl Write for ClosedFirst {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.client.write(buf)
        }

        fn flush(&mut self) -> io::Result<()> {
            let mut server = self.server.take().expect("a request is flushed once");
            let request = read_request(&mut server)?;
            assert_eq!(request, (Tool::Vcs, vec![b"log".to_vec()]));
            server.write_all(&self.reply)
        }
    }

    /// The outcome of an exchange with a server that sends the bytes `reply` and closes before
    /// the client reads.
    fn exchange_closed_first(reply: &[u8]) -> io::Result<Reply> {
        let (client, server) = UnixStream::pair()?;
        let mut stream = ClosedFirst {
            client,
            server: Some(server),
            reply: reply.to_vec(),
        };
        exchange(&mut stream, Tool::Vcs, &[b"log".to_vec()])
    }

    fn a_reply() -> (Reply, Vec<u8>) {
        let reply = Reply {
            exit: 3,
            stdout: b"out\n".to_vec(),
            stderr: b"err\n".to_vec(),
        };
        let mut frame = Vec::new();
        write_reply(&mut frame, &reply).unwrap();
        (reply, frame)
    }

    #[test]
    fn a_reply_is_returned_when_the_server_closed_first() {
        let (reply, frame) = a_reply();
        assert_eq!(exchange_closed_first(&frame).unwrap(), reply);
    }

    #[test]
    fn a_cut_or_absent_reply_is_an_error() {
        let (_, frame) = a_reply();
        for end in 0..frame.len() {
            let error = exchange_closed_first(&frame[..end]).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof, "cut at {end}");
        }
    }
}
