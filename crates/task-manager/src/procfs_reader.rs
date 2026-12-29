//! Allocation-free readers for `/proc/<pid>/{stat,io,cgroup,smaps_rollup}`.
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
	fcntl::{AtFlags, OFlag, openat},
	sys::stat::{Mode, fstatat},
};
use procfs::process::ProcState;

pub struct ProcFs {
	dir: Dir,
	path: String,
	stat_buf: Vec<u8>,
	io_buf: Vec<u8>,
	cgroup_buf: Vec<u8>,
	smaps_buf: Vec<u8>,
	cmdline_buf: Vec<u8>,
}

/// A process's resident memory, from `smaps_rollup`, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rollup {
	pub rss: u64,
	/// Proportional set size: like RSS, but each shared page divided evenly
	/// among the processes mapping it, so it adds up across processes.
	pub pss: u64,
}

/// The fields of `/proc/<pid>/stat` the task manager uses.
pub struct Stat {
	/// Byte range of the command name inside the stat buffer; see [`ProcFs::comm`].
	comm: Range<usize>,
	pub ppid: i32,
	pub uid: i32,
	pub state: Option<ProcState>,
	/// The kernel's `PF_*` flags.
	pub flags: u32,
	pub utime: u64,
	pub stime: u64,
	pub starttime: u64,
	/// Resident set size in pages (the same counter as `statm`'s `resident`).
	pub rss: u64,
}

/// `PF_KTHREAD` from `include/linux/sched.h`.
const PF_KTHREAD: u32 = 0x0020_0000;

impl Stat {
	pub fn is_kernel_thread(&self) -> bool {
		self.flags & PF_KTHREAD != 0
	}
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
			cgroup_buf: Vec::with_capacity(256),
			smaps_buf: Vec::with_capacity(1024),
			cmdline_buf: Vec::with_capacity(256),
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
		let mut stat = parse_stat(&self.stat_buf).ok_or(ReadError::Malformed)?;
		stat.uid = owner(&self.dir, &mut self.path, pid)?;
		Ok(stat)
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

	/// The process's RSS and PSS. Expensive: the kernel walks every mapping,
	/// taking tens of milliseconds for processes with gigabytes mapped. Needs
	/// ptrace access, like [`Self::io`].
	pub fn smaps_rollup(&mut self, pid: i32) -> Result<Rollup, ReadError> {
		read_into(
			&self.dir,
			&mut self.path,
			&mut self.smaps_buf,
			pid,
			"smaps_rollup",
		)?;
		parse_smaps_rollup(&self.smaps_buf).ok_or(ReadError::Malformed)
	}

	/// The process's first argument, `argv[0]`: usually the program's path.
	/// Empty for kernel threads and zombies.
	pub fn argv0(&mut self, pid: i32) -> Result<&[u8], ReadError> {
		read_into(
			&self.dir,
			&mut self.path,
			&mut self.cmdline_buf,
			pid,
			"cmdline",
		)?;
		Ok(self
			.cmdline_buf
			.split(|&b| b == 0)
			.next()
			.unwrap_or_default())
	}

	/// The process's cgroup v2 path, such as
	/// `/user.slice/user-1000.slice/user@1000.service/app.slice/foo.service`.
	pub fn cgroup(&mut self, pid: i32) -> Result<&str, ReadError> {
		read_into(
			&self.dir,
			&mut self.path,
			&mut self.cgroup_buf,
			pid,
			"cgroup",
		)?;
		parse_cgroup(&self.cgroup_buf).ok_or(ReadError::Malformed)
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

/// The owner of `/proc/<pid>`, which is the process's effective uid.
fn owner(dir: &Dir, path: &mut String, pid: i32) -> Result<i32, ReadError> {
	path.clear();
	write!(path, "{pid}").expect("writing to a String can't fail");
	let stat = fstatat(dir, path.as_str(), AtFlags::empty()).map_err(io::Error::from)?;
	Ok(stat.st_uid as i32)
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
	let ppid = parse_num(fields.next()?)?; // 4
	let flags = parse_num(fields.nth(4)?)?; // 9
	let utime = parse_num(fields.nth(4)?)?; // 14
	let stime = parse_num(fields.next()?)?; // 15
	let starttime = parse_num(fields.nth(6)?)?; // 22
	let rss = parse_num(fields.nth(1)?)?; // 24

	Some(Stat {
		comm: open + 1..close,
		ppid,
		uid: 0,
		state,
		flags,
		utime,
		stime,
		starttime,
		rss,
	})
}

/// Picks the unified (v2) hierarchy's line, `0::<path>`. Hybrid setups list
/// v1 controllers on other lines.
fn parse_cgroup(buf: &[u8]) -> Option<&str> {
	let line = buf
		.split(|&b| b == b'\n')
		.find_map(|line| line.strip_prefix(b"0::"))?;
	std::str::from_utf8(line).ok()
}

/// Picks the `Rss:` and `Pss:` lines, which are in kB.
fn parse_smaps_rollup(buf: &[u8]) -> Option<Rollup> {
	let (mut rss, mut pss) = (None, None);
	for line in buf.split(|&b| b == b'\n') {
		let kilobytes = |prefix: &[u8]| {
			let value = line.strip_prefix(prefix)?.strip_suffix(b" kB")?;
			parse_num::<u64>(value.trim_ascii_start()).map(|kb| kb * 1024)
		};
		if let Some(value) = kilobytes(b"Rss:") {
			rss = Some(value);
		} else if let Some(value) = kilobytes(b"Pss:") {
			pss = Some(value);
		}
	}
	Some(Rollup {
		rss: rss?,
		pss: pss?,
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
		assert_eq!(stat.ppid, 4);
		assert_eq!(stat.flags, 9);
		assert_eq!(stat.utime, 14);
		assert_eq!(stat.stime, 15);
		assert_eq!(stat.starttime, 22);
		assert_eq!(stat.rss, 24);
	}

	#[test]
	fn parses_smaps_rollup() {
		let rollup =
			b"55d0c3a1e000-7ffd2b1fe000 ---p 00000000 00:00 0                          [rollup]\n\
			Rss:                2048 kB\n\
			Pss:                1024 kB\n\
			Pss_Dirty:           512 kB\n\
			Pss_Anon:            768 kB\n";
		assert_eq!(
			parse_smaps_rollup(rollup),
			Some(Rollup {
				rss: 2048 * 1024,
				pss: 1024 * 1024,
			})
		);
		assert_eq!(parse_smaps_rollup(b"Rss: 1 kB\n"), None);
	}

	#[test]
	fn reads_own_smaps_rollup() {
		let mut proc_fs = ProcFs::open().unwrap();
		let rollup = proc_fs.smaps_rollup(std::process::id() as i32).unwrap();
		assert!(rollup.pss > 0 && rollup.pss <= rollup.rss);
	}

	#[test]
	fn parses_io() {
		let io = b"rchar: 1\nwchar: 2\nsyscr: 3\nsyscw: 4\nread_bytes: 5\nwrite_bytes: 6\ncancelled_write_bytes: 7\n";
		assert_eq!(parse_io(io), Some((5, 6)));
	}

	#[test]
	fn parses_cgroup() {
		assert_eq!(parse_cgroup(b"0::/init.scope\n"), Some("/init.scope"));
		assert_eq!(
			parse_cgroup(b"12:cpu,cpuacct:/foo\n0::/system.slice/a.service\n"),
			Some("/system.slice/a.service")
		);
		assert_eq!(parse_cgroup(b"12:cpu:/foo\n"), None);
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
		assert!(!stat.is_kernel_thread());
		assert_eq!(stat.ppid as u32, std::os::unix::process::parent_id());
		proc_fs.io(me).unwrap();
		assert!(!proc_fs.argv0(me).unwrap().is_empty());
		assert!(proc_fs.cgroup(me).unwrap().starts_with('/'));

		// kthreadd is pid 2 in the initial pid namespace.
		if let Ok(stat) = proc_fs.stat(2)
			&& proc_fs.comm(&stat) == b"kthreadd"
		{
			assert!(stat.is_kernel_thread());
		}
	}
}
