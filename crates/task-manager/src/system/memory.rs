//! Memory and swap usage.

use std::{io::Read, path::PathBuf};

use procfs::{Current, FromRead, Meminfo, ProcError};

use super::history::History;

/// Shares of all memory, as [`Mem`] splits it.
#[derive(Debug, Clone, Copy, Default)]
pub struct Sample {
	pub used: f32,
	pub gpu: f32,
	pub cache: f32,
	pub buffers: f32,
}

impl From<Mem> for Sample {
	fn from(value: Mem) -> Self {
		Self {
			used: value.used,
			gpu: value.gpu,
			cache: value.cache,
			buffers: value.buffers,
		}
	}
}

/// System RAM the GPUs use, in bytes, by where `/proc/meminfo` counts it:
/// drivers allocating through TTM (amdgpu, xe) take plain pages, counted as
/// used; i915 backs its buffers with shmem, counted in `Cached`.
#[derive(Debug, Clone, Copy, Default)]
pub struct GpuMemory {
	pub in_used: u64,
	pub in_cache: u64,
}

pub struct Memory {
	pub swaps: Vec<Swap>,
	pub meminfo: Meminfo,
	/// As of the last sample.
	pub gpu: GpuMemory,
	pub history: History<Sample>,
}

impl Memory {
	pub fn new(meminfo: Meminfo, gpu: GpuMemory) -> Self {
		let swaps = match Swaps::current() {
			Ok(swaps) => swaps.swaps,
			Err(e) => {
				log::warn!("Failed to read swaps: {e}");
				vec![]
			}
		};

		Self {
			swaps,
			meminfo,
			gpu,
			history: History::new(),
		}
	}

	/// `gpu` is the GPUs' use of system RAM this tick.
	pub fn sample(&mut self, gpu: GpuMemory) {
		self.gpu = gpu;
		if let Ok(meminfo) = Meminfo::current() {
			self.meminfo = meminfo;
			self.history.push(self.percentages().into());
		}

		match Swaps::current() {
			Ok(swaps) => self.swaps = swaps.swaps,
			Err(e) => log::warn!("Failed to read swaps: {e}"),
		}
	}

	pub fn percentages(&self) -> Mem {
		let total = self.meminfo.mem_total as f32;
		let free = self.meminfo.mem_free as f32;
		let buffers = self.meminfo.buffers as f32;
		let cache = (self.meminfo.cached + self.meminfo.s_reclaimable.unwrap_or(0)) as f32;
		let used = total - free - buffers - cache;

		// The GPUs' memory, taken out of where meminfo counts it.
		let gpu_in_used = (self.gpu.in_used as f32).clamp(0.0, used.max(0.0));
		let gpu_in_cache = (self.gpu.in_cache as f32).clamp(0.0, cache);
		let used = used - gpu_in_used;
		let cache = cache - gpu_in_cache;
		let gpu = gpu_in_used + gpu_in_cache;

		Mem {
			used: used / total,
			gpu: gpu / total,
			cache: cache / total,
			buffers: buffers / total,
			free: free / total,
		}
	}
}

/// Shares of `MemTotal`, adding up to 1.
pub struct Mem {
	/// Used by everything but the GPUs.
	pub used: f32,
	/// System RAM the GPUs use (see [`GpuMemory`]); an APU's carve-out is not
	/// part of `MemTotal` at all.
	pub gpu: f32,
	/// Page cache and reclaimable slab, less what of it is the GPUs'.
	pub cache: f32,
	pub buffers: f32,
	pub free: f32,
}

#[derive(Debug)]
struct Swaps {
	pub swaps: Vec<Swap>,
}

impl Current for Swaps {
	const PATH: &'static str = "/proc/swaps";
}

const SEP: [char; 2] = [' ', '\t'];

impl FromRead for Swaps {
	fn from_read<R: Read>(mut r: R) -> procfs::ProcResult<Self> {
		let mut buf = String::new();
		r.read_to_string(&mut buf)?;

		let mut lines = buf.lines();

		let header = lines
			.next()
			.ok_or_else(|| ProcError::Incomplete(Some(PathBuf::from("/proc/swaps"))))?;
		let header_items = header.split(SEP).filter(|c| !c.is_empty());
		let mut comp =
			header_items.zip(["Filename", "Type", "Size", "Used", "Priority"].into_iter());
		if !comp.all(|(a, b)| a == b) {
			return Err(ProcError::Incomplete(Some(PathBuf::from("/proc/swaps"))));
		}

		let mut swaps = lines.map(Swap::try_from).collect::<Result<Vec<_>, _>>()?;
		swaps.sort_by_key(|s| s.priority);

		Ok(Self { swaps })
	}
}

#[derive(Debug)]
pub enum SwapType {
	Partition,
	File,
}

impl<'a> TryFrom<&'a str> for SwapType {
	type Error = ProcError;

	fn try_from(value: &'a str) -> Result<Self, Self::Error> {
		match value {
			"partition" => Ok(Self::Partition),
			"file" => Ok(Self::File),
			ty => Err(ProcError::Other(format!("{ty} is not a known swap type"))),
		}
	}
}

#[derive(Debug)]
pub struct Swap {
	pub filename: String,
	pub ty: SwapType,
	pub size: usize,
	pub used: usize,
	pub priority: i32,
}

impl<'a> TryFrom<&'a str> for Swap {
	type Error = ProcError;

	fn try_from(value: &'a str) -> Result<Self, Self::Error> {
		let mut items = value.split(SEP).filter(|c| !c.is_empty());

		let mut next = || {
			items
				.next()
				.ok_or_else(|| ProcError::Incomplete(Some(PathBuf::from("/proc/swaps"))))
		};

		let filename = next()?.to_string();
		let ty = next()?.try_into()?;
		let size = next()?.parse()?;
		let used = next()?.parse()?;
		let priority = next()?.parse()?;

		Ok(Self {
			filename,
			ty,
			size,
			used,
			priority,
		})
	}
}
