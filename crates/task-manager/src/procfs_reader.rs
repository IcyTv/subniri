//! Allocation-free readers for `/proc/<pid>/{stat,io}`.
//!
//! `procfs::process::all_processes` allocates a path, an fd and a parsed struct
//! (including a `String` for `comm`) per process per refresh. Here the `/proc`
//! directory stays open across refreshes, files are opened relative to it, and
//! their contents are read into reused buffers and parsed in place.

use std::{
	fmt::{self, Write as _},
	fs::File,
	io::{self, Read},
	ops::Range,
};

use nix::{
	dir::Dir,
	errno::Errno,
	fcntl::{OFlag, openat},
	sys::stat::Mode,
};
use procfs::process::ProcState;

pub struct ProcFs {
	dir: Dir,
	path: String,
	stat_buf: Vec<u8>,
	io_buf: Vec<u8>,
}

/// The fields of `/proc/<pid>/stat` the task manager uses.
pub struct Stat {
	/// Byte range of the command name inside the stat buffer; see [`ProcFs::comm`].
	comm: Range<usize>,
	pub state: Option<ProcState>,
	pub utime: u64,
	pub stime: u64,
	pub starttime: u64,
	/// Resident set size in pages (the same counter as `statm`'s `resident`).
	pub rss: u64,
}

#[derive(Debug)]
pub enum ReadError {
	/// The process exited before or while it was read.
	Gone,
	/// Reading needs privileges we lack (`io` requires ptrace access).
	Denied,
	Malformed,
	Io(io::Error),
}

impl fmt::Display for ReadError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::Gone => f.write_str("process exited"),
			Self::Denied => f.write_str("permission denied"),
			Self::Malformed => f.write_str("unexpected file format"),
			Self::Io(error) => error.fmt(f),
		}
	}
}

impl From<io::Error> for ReadError {
	fn from(error: io::Error) -> Self {
		match error.raw_os_error().map(Errno::from_raw) {
			Some(Errno::ENOENT | Errno::ESRCH) => Self::Gone,
			Some(Errno::EACCES | Errno::EPERM) => Self::Denied,
			_ => Self::Io(error),
		}
	}
}

impl ProcFs {
	pub fn open() -> nix::Result<Self> {
		let dir = Dir::open(
			"/proc",
			OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_CLOEXEC,
			Mode::empty(),
		)?;
		Ok(Self {
			dir,
			path: String::with_capacity(32),
			stat_buf: Vec::with_capacity(512),
			io_buf: Vec::with_capacity(256),
		})
	}

	/// Replaces the contents of `pids` with the ids of all current processes.
	pub fn list_pids(&mut self, pids: &mut Vec<i32>) -> nix::Result<()> {
		pids.clear();
		// Dropping the iterator rewinds the directory, so the next call rescans.
		for entry in self.dir.iter() {
			if let Some(pid) = parse_num(entry?.file_name().to_bytes()) {
				pids.push(pid);
			}
		}
		Ok(())
	}

	pub fn stat(&mut self, pid: i32) -> Result<Stat, ReadError> {
		read_into(&self.dir, &mut self.path, &mut self.stat_buf, pid, "stat")?;
		parse_stat(&self.stat_buf).ok_or(ReadError::Malformed)
	}

	/// The command name of the last [`ProcFs::stat`] result.
	pub fn comm(&self, stat: &Stat) -> &[u8] {
		&self.stat_buf[stat.comm.clone()]
	}

	/// Returns `(read_bytes, write_bytes)`.
	pub fn io(&mut self, pid: i32) -> Result<(u64, u64), ReadError> {
		read_into(&self.dir, &mut self.path, &mut self.io_buf, pid, "io")?;
		parse_io(&self.io_buf).ok_or(ReadError::Malformed)
	}
}

fn read_into(
	dir: &Dir, path: &mut String, buf: &mut Vec<u8>, pid: i32, file: &str,
) -> Result<(), ReadError> {
	path.clear();
	write!(path, "{pid}/{file}").expect("writing to a String can't fail");
	let fd = openat(
		dir,
		path.as_str(),
		OFlag::O_RDONLY | OFlag::O_CLOEXEC,
		Mode::empty(),
	)
	.map_err(io::Error::from)?;
	buf.clear();
	File::from(fd).read_to_end(buf)?;
	Ok(())
}

fn parse_stat(buf: &[u8]) -> Option<Stat> {
	// `comm` may itself contain spaces and parentheses, so it ends at the *last* ')'.
	let open = buf.iter().position(|&b| b == b'(')?;
	let close = buf.iter().rposition(|&b| b == b')')?;
	let mut fields = buf.get(close + 2..)?.split(|&b| b == b' ');

	// Field numbers as in proc_pid_stat(5); the first after `comm` is 3.
	let state = fields
		.next()?
		.first()
		.and_then(|&c| ProcState::from_char(c as char));
	let utime = parse_num(fields.nth(10)?)?; // 14
	let stime = parse_num(fields.next()?)?; // 15
	let starttime = parse_num(fields.nth(6)?)?; // 22
	let rss = parse_num(fields.nth(1)?)?; // 24

	Some(Stat {
		comm: open + 1..close,
		state,
		utime,
		stime,
		starttime,
		rss,
	})
}

fn parse_io(buf: &[u8]) -> Option<(u64, u64)> {
	let (mut read, mut write) = (None, None);
	for line in buf.split(|&b| b == b'\n') {
		if let Some(value) = line.strip_prefix(b"read_bytes: ") {
			read = parse_num(value);
		} else if let Some(value) = line.strip_prefix(b"write_bytes: ") {
			write = parse_num(value);
		}
	}
	Some((read?, write?))
}

fn parse_num<T: std::str::FromStr>(bytes: &[u8]) -> Option<T> {
	if bytes.is_empty() || !bytes.iter().all(u8::is_ascii_digit) {
		return None;
	}
	std::str::from_utf8(bytes).ok()?.parse().ok()
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn parses_stat_fields_by_position() {
		// Every numeric field holds its own field number, so a wrong offset shows up.
		let rest = (4..=52)
			.map(|n| n.to_string())
			.collect::<Vec<_>>()
			.join(" ");
		let line = format!("42 (we) (ird) S {rest}\n");
		let stat = parse_stat(line.as_bytes()).unwrap();

		assert_eq!(&line.as_bytes()[stat.comm.clone()], b"we) (ird");
		assert_eq!(stat.state, Some(ProcState::Sleeping));
		assert_eq!(stat.utime, 14);
		assert_eq!(stat.stime, 15);
		assert_eq!(stat.starttime, 22);
		assert_eq!(stat.rss, 24);
	}

	#[test]
	fn parses_io() {
		let io = b"rchar: 1\nwchar: 2\nsyscr: 3\nsyscw: 4\nread_bytes: 5\nwrite_bytes: 6\ncancelled_write_bytes: 7\n";
		assert_eq!(parse_io(io), Some((5, 6)));
	}

	#[test]
	fn reads_own_process() {
		let mut proc_fs = ProcFs::open().unwrap();
		let mut pids = Vec::new();
		proc_fs.list_pids(&mut pids).unwrap();
		let me = std::process::id() as i32;
		assert!(pids.contains(&me));

		// Listing twice must rescan rather than return an exhausted directory.
		proc_fs.list_pids(&mut pids).unwrap();
		assert!(pids.contains(&me));

		let stat = proc_fs.stat(me).unwrap();
		assert!(stat.rss > 0);
		assert!(!proc_fs.comm(&stat).is_empty());
		proc_fs.io(me).unwrap();
	}
}
