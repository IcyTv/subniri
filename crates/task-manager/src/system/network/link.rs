//! What the kernel knows about an interface: whether its link is up, its
//! traffic counters, wired link speed and addresses.

use std::{
	fs,
	net::{IpAddr, Ipv6Addr},
	path::Path,
};

use nix::{ifaddrs::getifaddrs, net::if_::InterfaceFlags};

/// Whether the interface is administratively up (`IFF_UP`) and its link is
/// usable per `operstate`.
pub fn link_up(interface: &Path) -> bool {
	// `flags` is text, e.g. `0x1003\n`, not raw bytes.
	let flags = match fs::read_to_string(interface.join("flags")) {
		Ok(flags) => flags,
		Err(e) => {
			log::warn!("Failed to read flags, treating as unconnected: {e}");
			return false;
		}
	};
	let flags = u32::from_str_radix(flags.trim().trim_start_matches("0x"), 16).unwrap_or(0);
	if flags & InterfaceFlags::IFF_UP.bits() as u32 == 0 {
		return false;
	}

	match fs::read_to_string(interface.join("operstate")) {
		Ok(state) => OpState::from(state.trim()).connected(),
		Err(e) => {
			log::warn!("Failed to read operstate, treating as unconnected: {e}");
			false
		}
	}
}

/// RFC 2863 operational state, as in `/sys/class/net/<if>/operstate`.
enum OpState {
	Up,
	Down,
	Dormant,
	LowerLayerDown,
	Unknown,
	NotPresent,
	Testing,
}

impl OpState {
	fn connected(&self) -> bool {
		// Many drivers (and virtual interfaces) never report a state.
		matches!(self, OpState::Up | OpState::Unknown)
	}
}

impl From<&str> for OpState {
	fn from(value: &str) -> Self {
		match value {
			"up" => Self::Up,
			"down" => Self::Down,
			"dormant" => Self::Dormant,
			"lowerlayerdown" => Self::LowerLayerDown,
			"notpresent" => Self::NotPresent,
			"testing" => Self::Testing,
			_ => Self::Unknown,
		}
	}
}

/// Cumulative byte counters from `/sys/class/net/<if>/statistics`, counted
/// since the interface appeared: at boot for built-in hardware, at plug-in for
/// USB adapters.
#[derive(Debug, Clone, Copy)]
pub struct Counters {
	pub received: u64,
	pub sent: u64,
}

impl Counters {
	pub fn read(interface: &Path) -> Option<Self> {
		let read = |name: &str| -> Option<u64> {
			fs::read_to_string(interface.join("statistics").join(name))
				.ok()?
				.trim()
				.parse()
				.ok()
		};
		Some(Self {
			received: read("rx_bytes")?,
			sent: read("tx_bytes")?,
		})
	}
}

/// The negotiated speed of a wired link in Mbit/s; `None` for wireless
/// interfaces, which have no `speed`, and for a link that is down (`-1`).
pub fn link_speed(interface: &Path) -> Option<u32> {
	let speed: i64 = fs::read_to_string(interface.join("speed"))
		.ok()?
		.trim()
		.parse()
		.ok()?;
	u32::try_from(speed).ok().filter(|&speed| speed > 0)
}

/// An address assigned to an interface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Address {
	pub ip: IpAddr,
	pub prefix_len: u8,
	/// An IPv6 privacy address (RFC 8981): the one outgoing connections use,
	/// replaced every day or so.
	pub temporary: bool,
}

impl Address {
	/// An IPv6 unique local address (`fc00::/7`): routable within the site,
	/// but not on the internet.
	pub fn is_unique_local(&self) -> bool {
		matches!(self.ip, IpAddr::V6(ip) if ip.segments()[0] & 0xfe00 == 0xfc00)
	}

	/// Reachable from, and seen by, the internet, so it identifies this
	/// machine and network to anyone who sees it: global IPv6 other than
	/// unique local, and IPv4 outside the private and carrier-grade NAT
	/// ranges (e.g. on some mobile or server connections).
	pub fn is_public(&self) -> bool {
		match self.ip {
			IpAddr::V4(ip) => {
				// 100.64.0.0/10, `Ipv4Addr::is_shared` being unstable.
				let shared = ip.octets()[0] == 100 && ip.octets()[1] & 0xc0 == 64;
				!ip.is_private() && !shared
			}
			IpAddr::V6(_) => !self.is_unique_local(),
		}
	}
}

/// From `<linux/if_addr.h>`.
const IFA_F_TEMPORARY: u8 = 0x01;
const IFA_F_DADFAILED: u8 = 0x08;
const IFA_F_DEPRECATED: u8 = 0x20;
const IFA_F_TENTATIVE: u8 = 0x40;
/// `RT_SCOPE_UNIVERSE`; link-local addresses have `RT_SCOPE_LINK`.
const SCOPE_GLOBAL: u8 = 0x00;

/// The addresses other hosts can reach `interface` at: IPv4 except
/// link-local (`169.254/16`), and IPv6 of global scope (including unique
/// local) that passed duplicate detection and aren't being retired.
///
/// Ordered most useful first: IPv4, then global IPv6 and then unique local
/// IPv6, each stable before temporary. The sort is stable, so the kernel's
/// order holds within each group.
pub fn usable_addresses(interface: &str) -> Vec<Address> {
	let mut out = ipv4_addresses(interface);
	out.extend(ipv6_addresses(interface));
	out.sort_by_key(|address| match address.ip {
		IpAddr::V4(_) => 0,
		IpAddr::V6(_) => 1 + 2 * u8::from(address.is_unique_local()) + u8::from(address.temporary),
	});
	out
}

/// [`usable_addresses`] split into what a card shows up front and the rest.
#[derive(Debug, Clone, Default)]
pub struct PrimaryAddresses<'a> {
	pub ipv4: Option<&'a Address>,
	/// A global IPv6 address, the stable one if there is one. Never unique
	/// local, as that would pass for one reachable from the internet.
	pub ipv6: Option<&'a Address>,
	/// Everything else, in the same order.
	pub rest: Vec<&'a Address>,
}

/// Picks the primary addresses from `addresses` ordered as by
/// [`usable_addresses`]: the first IPv4 and the first global IPv6.
pub fn primary_addresses(addresses: &[Address]) -> PrimaryAddresses<'_> {
	let mut primary = PrimaryAddresses::default();
	for address in addresses {
		let slot = match address.ip {
			IpAddr::V4(_) => &mut primary.ipv4,
			IpAddr::V6(_) if !address.is_unique_local() => &mut primary.ipv6,
			IpAddr::V6(_) => {
				primary.rest.push(address);
				continue;
			}
		};
		match slot {
			None => *slot = Some(address),
			Some(_) => primary.rest.push(address),
		}
	}
	primary
}

fn ipv4_addresses(interface: &str) -> Vec<Address> {
	let addrs = match getifaddrs() {
		Ok(addrs) => addrs,
		Err(error) => {
			log::warn!("getifaddrs failed: {error}");
			return Vec::new();
		}
	};

	addrs
		.filter(|ifa| ifa.interface_name == interface)
		.filter_map(|ifa| {
			let ip = ifa.address?.as_sockaddr_in()?.ip();
			if ip.is_link_local() || ip.is_loopback() {
				return None;
			}
			let prefix_len = ifa
				.netmask
				.and_then(|mask| Some(mask.as_sockaddr_in()?.ip().to_bits().count_ones() as u8))
				.unwrap_or(32);
			Some(Address {
				ip: ip.into(),
				prefix_len,
				temporary: false,
			})
		})
		.collect()
}

/// From `/proc/net/if_inet6`, which unlike `getifaddrs` carries each
/// address's scope and flags. Each line is `address ifindex prefix_len scope
/// flags name`, all but the name in hex.
fn ipv6_addresses(interface: &str) -> Vec<Address> {
	let Ok(table) = fs::read_to_string("/proc/net/if_inet6") else {
		// IPv6 disabled.
		return Vec::new();
	};

	table
		.lines()
		.filter_map(|line| {
			let fields: Vec<&str> = line.split_ascii_whitespace().collect();
			let [address, _index, prefix_len, scope, flags, name] = fields[..] else {
				return None;
			};
			if name != interface {
				return None;
			}
			let hex = |field: &str| u8::from_str_radix(field, 16).ok();
			let (prefix_len, scope, flags) = (hex(prefix_len)?, hex(scope)?, hex(flags)?);
			if scope != SCOPE_GLOBAL
				|| flags & (IFA_F_TENTATIVE | IFA_F_DADFAILED | IFA_F_DEPRECATED) != 0
			{
				return None;
			}
			Some(Address {
				ip: Ipv6Addr::from(u128::from_str_radix(address, 16).ok()?).into(),
				prefix_len,
				temporary: flags & IFA_F_TEMPORARY != 0,
			})
		})
		.collect()
}
