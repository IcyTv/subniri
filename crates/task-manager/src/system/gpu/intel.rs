//! Intel's memory region queries, made on the GPU's render node: what sysfs
//! doesn't have. Layouts from the kernel's `include/uapi/drm/xe_drm.h` and
//! `i915_drm.h`.
//!
//! - xe's `DRM_IOCTL_XE_DEVICE_QUERY` (`DRM_XE_DEVICE_QUERY_MEM_REGIONS`)
//!   gives every region's size and use, unprivileged.
//! - i915's `DRM_IOCTL_I915_QUERY` (`DRM_I915_QUERY_MEMORY_REGIONS`) gives
//!   sizes; use only with `CAP_PERFMON` (or `CAP_SYS_ADMIN`), else it reports
//!   every region as empty.
//!
//! Both are called twice: once to learn the reply's size, once to fill it.

use std::{fs::OpenOptions, io, os::fd::AsRawFd, path::Path};

use super::MemoryUsage;

/// `DRM_COMMAND_BASE`: driver ioctls are numbered from here.
const DRM_COMMAND_BASE: u8 = 0x40;

/// `struct drm_xe_device_query`.
#[repr(C)]
#[derive(Debug, Default)]
struct XeDeviceQuery {
	extensions: u64,
	query: u32,
	size: u32,
	data: u64,
	reserved: [u64; 2],
}

/// `struct drm_i915_query`.
#[repr(C)]
#[derive(Debug, Default)]
struct I915Query {
	num_items: u32,
	flags: u32,
	items_ptr: u64,
}

/// `struct drm_i915_query_item`.
#[repr(C)]
#[derive(Debug, Default)]
struct I915QueryItem {
	query_id: u64,
	/// The reply's size; set by the kernel when 0, negative on error.
	length: i32,
	flags: u32,
	data_ptr: u64,
}

const XE_DEVICE_QUERY_MEM_REGIONS: u32 = 1;
const I915_QUERY_MEMORY_REGIONS: u64 = 4;

nix::ioctl_readwrite!(
	xe_device_query,
	b'd',
	DRM_COMMAND_BASE + 0x00,
	XeDeviceQuery
);
nix::ioctl_readwrite!(i915_query, b'd', DRM_COMMAND_BASE + 0x39, I915Query);

/// A GPU's memory as its regions report it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Regions {
	/// The device-local regions, summed (multi-tile cards have several).
	pub vram: Option<MemoryUsage>,
	/// System memory: on xe, what the GPU may map (the GTT manager's size)
	/// and has mapped.
	pub system: Option<MemoryUsage>,
}

/// Queries an xe GPU's memory regions on its render node.
pub fn xe_regions(render_node: &Path) -> io::Result<Regions> {
	let file = OpenOptions::new()
		.read(true)
		.write(true)
		.open(render_node)?;
	let fd = file.as_raw_fd();

	let mut query = XeDeviceQuery {
		query: XE_DEVICE_QUERY_MEM_REGIONS,
		..XeDeviceQuery::default()
	};
	// SAFETY: `query` is a valid `drm_xe_device_query`; with `size` 0 the
	// kernel only writes the size it needs.
	unsafe { xe_device_query(fd, &raw mut query) }?;

	let mut buffer = aligned_buffer(query.size as usize);
	query.data = buffer.as_mut_ptr() as u64;
	// SAFETY: `data` points to `size` writable bytes, which outlive the call.
	unsafe { xe_device_query(fd, &raw mut query) }?;

	Ok(parse_xe(&bytes(&buffer, query.size as usize)))
}

/// Queries an i915 GPU's memory regions on its render node. Use is only
/// filled in when `privileged` (`CAP_PERFMON`), as the kernel otherwise
/// reports every region as empty.
pub fn i915_regions(render_node: &Path, privileged: bool) -> io::Result<Regions> {
	let file = OpenOptions::new()
		.read(true)
		.write(true)
		.open(render_node)?;
	let fd = file.as_raw_fd();

	let mut item = I915QueryItem {
		query_id: I915_QUERY_MEMORY_REGIONS,
		..I915QueryItem::default()
	};
	let mut query = I915Query {
		num_items: 1,
		items_ptr: (&raw mut item) as u64,
		..I915Query::default()
	};
	// SAFETY: `items_ptr` points to one valid item; with `length` 0 the
	// kernel only writes the length it needs.
	unsafe { i915_query(fd, &raw mut query) }?;
	let length =
		usize::try_from(item.length).map_err(|_| io::Error::from_raw_os_error(-item.length))?;

	let mut buffer = aligned_buffer(length);
	item.data_ptr = buffer.as_mut_ptr() as u64;
	// SAFETY: `data_ptr` points to `length` writable bytes, which outlive the
	// call.
	unsafe { i915_query(fd, &raw mut query) }?;
	if item.length < 0 {
		return Err(io::Error::from_raw_os_error(-item.length));
	}

	Ok(parse_i915(&bytes(&buffer, length), privileged))
}

/// Whether we may read i915's region use: the kernel's `perfmon_capable()`,
/// `CAP_PERFMON` or `CAP_SYS_ADMIN` in our effective set.
pub fn perfmon_capable() -> bool {
	const CAP_SYS_ADMIN: u32 = 21;
	const CAP_PERFMON: u32 = 38;
	let Ok(status) = std::fs::read_to_string("/proc/self/status") else {
		return false;
	};
	status
		.lines()
		.find_map(|line| line.strip_prefix("CapEff:"))
		.and_then(|mask| u64::from_str_radix(mask.trim(), 16).ok())
		.is_some_and(|mask| mask & (1 << CAP_PERFMON | 1 << CAP_SYS_ADMIN) != 0)
}

/// `size` zeroed bytes, 8-byte aligned for the reply's 64-bit fields.
fn aligned_buffer(size: usize) -> Vec<u64> {
	vec![0; size.div_ceil(8)]
}

fn bytes(buffer: &[u64], size: usize) -> Vec<u8> {
	let mut bytes: Vec<u8> = buffer.iter().flat_map(|word| word.to_ne_bytes()).collect();
	bytes.truncate(size);
	bytes
}

fn u16_at(bytes: &[u8], offset: usize) -> Option<u16> {
	Some(u16::from_ne_bytes(
		bytes.get(offset..offset + 2)?.try_into().ok()?,
	))
}

fn u32_at(bytes: &[u8], offset: usize) -> Option<u32> {
	Some(u32::from_ne_bytes(
		bytes.get(offset..offset + 4)?.try_into().ok()?,
	))
}

fn u64_at(bytes: &[u8], offset: usize) -> Option<u64> {
	Some(u64::from_ne_bytes(
		bytes.get(offset..offset + 8)?.try_into().ok()?,
	))
}

/// Adds a region to a sum over regions of its kind.
fn add(sum: &mut Option<MemoryUsage>, used: u64, total: u64) {
	let sum = sum.get_or_insert(MemoryUsage {
		used: 0,
		total: Some(0),
	});
	sum.used += used;
	sum.total = Some(sum.total.unwrap_or(0) + total);
}

/// `struct drm_xe_query_mem_regions`: `num_mem_regions` and padding, then
/// 88-byte `struct drm_xe_mem_region`s (`mem_class` at 0, `total_size` at
/// 8, `used` at 16).
fn parse_xe(reply: &[u8]) -> Regions {
	const HEADER: usize = 8;
	const REGION: usize = 88;
	const SYSMEM: u16 = 0;
	const VRAM: u16 = 1;

	let mut regions = Regions::default();
	let count = u32_at(reply, 0).unwrap_or(0) as usize;
	for index in 0..count {
		let region = HEADER + index * REGION;
		let (Some(class), Some(total), Some(used)) = (
			u16_at(reply, region),
			u64_at(reply, region + 8),
			u64_at(reply, region + 16),
		) else {
			break;
		};
		match class {
			SYSMEM => add(&mut regions.system, used, total),
			VRAM => add(&mut regions.vram, used, total),
			_ => {}
		}
	}
	regions
}

/// `struct drm_i915_query_memory_regions`: `num_regions` and three reserved
/// words, then 88-byte `struct drm_i915_memory_region_info`s
/// (`memory_class` at 0, `probed_size` at 8, `unallocated_size` at 16).
/// Only device memory: the system region's size is all of RAM, which says
/// nothing about the GPU.
fn parse_i915(reply: &[u8], privileged: bool) -> Regions {
	const HEADER: usize = 16;
	const REGION: usize = 88;
	const DEVICE: u16 = 1;

	let mut regions = Regions::default();
	let count = u32_at(reply, 0).unwrap_or(0) as usize;
	for index in 0..count {
		let region = HEADER + index * REGION;
		let (Some(class), Some(probed), Some(unallocated)) = (
			u16_at(reply, region),
			u64_at(reply, region + 8),
			u64_at(reply, region + 16),
		) else {
			break;
		};
		if class == DEVICE {
			let used = if privileged {
				probed.saturating_sub(unallocated)
			} else {
				0
			};
			add(&mut regions.vram, used, probed);
		}
	}
	regions
}

#[cfg(test)]
mod tests {
	use super::*;

	fn region(class: u16, a: u64, b: u64) -> Vec<u8> {
		let mut region = vec![0u8; 88];
		region[0..2].copy_from_slice(&class.to_ne_bytes());
		region[8..16].copy_from_slice(&a.to_ne_bytes());
		region[16..24].copy_from_slice(&b.to_ne_bytes());
		region
	}

	#[test]
	fn struct_sizes_match_the_kernel() {
		assert_eq!(size_of::<XeDeviceQuery>(), 40);
		assert_eq!(size_of::<I915Query>(), 16);
		assert_eq!(size_of::<I915QueryItem>(), 24);
	}

	#[test]
	fn request_codes_match_the_kernel() {
		// DRM_IOCTL_XE_DEVICE_QUERY and DRM_IOCTL_I915_QUERY.
		assert_eq!(
			nix::request_code_readwrite!(b'd', DRM_COMMAND_BASE, size_of::<XeDeviceQuery>()),
			0xc028_6440
		);
		assert_eq!(
			nix::request_code_readwrite!(b'd', DRM_COMMAND_BASE + 0x39, size_of::<I915Query>()),
			0xc010_6479
		);
	}

	#[test]
	fn parses_xe_regions() {
		let mut reply = vec![0u8; 8];
		reply[0..4].copy_from_slice(&3u32.to_ne_bytes());
		reply.extend(region(0, 8 << 30, 1 << 30));
		reply.extend(region(1, 16 << 30, 2 << 30));
		reply.extend(region(1, 16 << 30, 3 << 30));
		let regions = parse_xe(&reply);
		assert_eq!(
			regions.system,
			Some(MemoryUsage {
				used: 1 << 30,
				total: Some(8 << 30)
			})
		);
		assert_eq!(
			regions.vram,
			Some(MemoryUsage {
				used: 5 << 30,
				total: Some(32 << 30)
			})
		);
	}

	#[test]
	fn parses_i915_regions() {
		let mut reply = vec![0u8; 16];
		reply[0..4].copy_from_slice(&2u32.to_ne_bytes());
		reply.extend(region(0, 32 << 30, 30 << 30));
		reply.extend(region(1, 16 << 30, 12 << 30));
		let regions = parse_i915(&reply, true);
		assert_eq!(regions.system, None);
		assert_eq!(
			regions.vram,
			Some(MemoryUsage {
				used: 4 << 30,
				total: Some(16 << 30)
			})
		);
		assert_eq!(
			parse_i915(&reply, false).vram.map(|vram| vram.used),
			Some(0)
		);
	}

	#[test]
	fn ignores_truncated_replies() {
		let mut reply = vec![0u8; 8];
		reply[0..4].copy_from_slice(&2u32.to_ne_bytes());
		reply.extend(region(1, 16 << 30, 2 << 30));
		assert_eq!(parse_xe(&reply).vram.map(|vram| vram.used), Some(2 << 30));
	}
}
