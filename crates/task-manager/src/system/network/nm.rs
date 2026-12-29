//! What NetworkManager, and ModemManager for mobile broadband, know about an
//! interface: internet connectivity, the connection it carries, whether that
//! is metered, and the radio link's quality.

use zbus::{proxy::CacheProperties, zvariant::OwnedObjectPath};

/// NetworkManager's `NMConnectivityState`: how far traffic gets, as found by
/// its periodic check against a known URL.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Connectivity {
	/// Checking is disabled or hasn't run yet.
	Unknown,
	/// No route off the host.
	None,
	/// The check is redirected to a captive portal.
	Portal,
	/// A route exists, but the internet isn't reachable.
	Limited,
	Full,
}

impl From<u32> for Connectivity {
	fn from(value: u32) -> Self {
		match value {
			1 => Self::None,
			2 => Self::Portal,
			3 => Self::Limited,
			4 => Self::Full,
			_ => Self::Unknown,
		}
	}
}

/// NetworkManager's `NMMetered`: whether traffic on the connection costs
/// money or counts against a cap. Set by the user on the connection profile,
/// or guessed, e.g. for a modem or a phone's hotspot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Metered {
	Unknown,
	Yes,
	No,
	GuessYes,
	GuessNo,
}

impl Metered {
	pub fn is_metered(self) -> bool {
		matches!(self, Self::Yes | Self::GuessYes)
	}
}

impl From<u32> for Metered {
	fn from(value: u32) -> Self {
		match value {
			1 => Self::Yes,
			2 => Self::No,
			3 => Self::GuessYes,
			4 => Self::GuessNo,
			_ => Self::Unknown,
		}
	}
}

/// One interface as NetworkManager sees it.
#[derive(Debug, Clone)]
pub struct DeviceInfo {
	/// The better of its IPv4 and IPv6 checks.
	pub connectivity: Connectivity,
	/// The active connection profile's name, e.g. `Wired connection 1`; for
	/// Wi-Fi usually the SSID. `None` while disconnected.
	pub connection: Option<String>,
	pub metered: Metered,
	pub link: Link,
}

impl DeviceInfo {
	/// The network's name to show: the SSID for Wi-Fi, the operator for a
	/// modem, and the connection profile's name otherwise.
	pub fn network_name(&self) -> Option<&str> {
		match &self.link {
			Link::Wifi(Wifi {
				ssid: Some(ssid), ..
			}) => Some(ssid),
			Link::Modem(Modem {
				operator: Some(operator),
				..
			}) => Some(operator),
			_ => self.connection.as_deref(),
		}
	}
}

/// The kind of device, with what is specific to it.
#[derive(Debug, Clone)]
pub enum Link {
	/// Its speed is in sysfs, see [`super::link::link_speed`].
	Ethernet,
	Wifi(Wifi),
	Modem(Modem),
	Other,
}

#[derive(Debug, Clone, Default)]
pub struct Wifi {
	/// `None` while not associated, or for a hidden network.
	pub ssid: Option<String>,
	/// Signal strength, `0..=100`.
	pub strength: Option<u8>,
	/// The current transmit rate, in kbit/s.
	pub bitrate_kbps: Option<u32>,
	/// The channel's frequency, e.g. 2412 or 5180; tells the band apart.
	pub frequency_mhz: Option<u32>,
}

/// From ModemManager; empty when it isn't running.
#[derive(Debug, Clone, Default)]
pub struct Modem {
	/// The network operator's name, e.g. `Vodafone`.
	pub operator: Option<String>,
	/// Signal quality, `0..=100`.
	pub signal: Option<u8>,
	/// The radio generation in use: `5G`, `4G`, `3G` or `2G`.
	pub generation: Option<&'static str>,
}

#[zbus::proxy(
	interface = "org.freedesktop.NetworkManager",
	default_service = "org.freedesktop.NetworkManager",
	default_path = "/org/freedesktop/NetworkManager",
	gen_blocking = false
)]
trait NetworkManager {
	fn get_device_by_ip_iface(&self, iface: &str) -> zbus::Result<OwnedObjectPath>;
}

#[zbus::proxy(
	interface = "org.freedesktop.NetworkManager.Device",
	default_service = "org.freedesktop.NetworkManager",
	gen_blocking = false
)]
trait Device {
	#[zbus(property)]
	fn ip4_connectivity(&self) -> zbus::Result<u32>;
	#[zbus(property)]
	fn ip6_connectivity(&self) -> zbus::Result<u32>;
	/// `NMDeviceType`.
	#[zbus(property)]
	fn device_type(&self) -> zbus::Result<u32>;
	#[zbus(property)]
	fn active_connection(&self) -> zbus::Result<OwnedObjectPath>;
	#[zbus(property)]
	fn metered(&self) -> zbus::Result<u32>;
	/// For a modem, its ModemManager object path.
	#[zbus(property)]
	fn udi(&self) -> zbus::Result<String>;
}

#[zbus::proxy(
	interface = "org.freedesktop.NetworkManager.Connection.Active",
	default_service = "org.freedesktop.NetworkManager",
	gen_blocking = false
)]
trait ActiveConnection {
	#[zbus(property)]
	fn id(&self) -> zbus::Result<String>;
}

#[zbus::proxy(
	interface = "org.freedesktop.NetworkManager.Device.Wireless",
	default_service = "org.freedesktop.NetworkManager",
	gen_blocking = false
)]
trait Wireless {
	#[zbus(property)]
	fn active_access_point(&self) -> zbus::Result<OwnedObjectPath>;
	#[zbus(property)]
	fn bitrate(&self) -> zbus::Result<u32>;
}

#[zbus::proxy(
	interface = "org.freedesktop.NetworkManager.AccessPoint",
	default_service = "org.freedesktop.NetworkManager",
	gen_blocking = false
)]
trait AccessPoint {
	#[zbus(property)]
	fn ssid(&self) -> zbus::Result<Vec<u8>>;
	#[zbus(property)]
	fn strength(&self) -> zbus::Result<u8>;
	#[zbus(property)]
	fn frequency(&self) -> zbus::Result<u32>;
}

#[zbus::proxy(
	interface = "org.freedesktop.ModemManager1.Modem",
	default_service = "org.freedesktop.ModemManager1",
	gen_blocking = false
)]
trait MmModem {
	/// The quality in percent, and whether it was measured recently.
	#[zbus(property)]
	fn signal_quality(&self) -> zbus::Result<(u32, bool)>;
	/// `MMModemAccessTechnology` flags.
	#[zbus(property)]
	fn access_technologies(&self) -> zbus::Result<u32>;
}

#[zbus::proxy(
	interface = "org.freedesktop.ModemManager1.Modem.Modem3gpp",
	default_service = "org.freedesktop.ModemManager1",
	gen_blocking = false
)]
trait Modem3gpp {
	#[zbus(property)]
	fn operator_name(&self) -> zbus::Result<String>;
}

/// `NMDeviceType` values.
const DEVICE_ETHERNET: u32 = 1;
const DEVICE_WIFI: u32 = 2;
const DEVICE_MODEM: u32 = 8;

/// The system bus, for [`query`].
pub async fn connect() -> Result<zbus::Connection, String> {
	zbus::Connection::system()
		.await
		.map_err(|error| error.to_string())
}

/// What NetworkManager knows about each of `interfaces`; `None` for one it
/// doesn't manage, or for all if it isn't running.
pub async fn query(
	connection: zbus::Connection, interfaces: Vec<String>,
) -> Vec<(String, Option<DeviceInfo>)> {
	let manager = match NetworkManagerProxy::new(&connection).await {
		Ok(manager) => Some(manager),
		Err(error) => {
			log::debug!("NetworkManager unavailable: {error}");
			None
		}
	};

	let mut out = Vec::with_capacity(interfaces.len());
	for interface in interfaces {
		let info = match &manager {
			Some(manager) => device_info(&connection, manager, &interface).await,
			None => None,
		};
		out.push((interface, info));
	}
	out
}

async fn device_info(
	connection: &zbus::Connection, manager: &NetworkManagerProxy<'_>, interface: &str,
) -> Option<DeviceInfo> {
	// Fails for interfaces NetworkManager doesn't manage, and for a modem's
	// network interface while it isn't connected.
	let path = manager.get_device_by_ip_iface(interface).await.ok()?;
	let device: DeviceProxy = at(connection, path.clone()).await?;

	let ip4 = device.ip4_connectivity().await.map(Connectivity::from);
	let ip6 = device.ip6_connectivity().await.map(Connectivity::from);
	let connectivity = match (ip4, ip6) {
		(Ok(ip4), Ok(ip6)) => ip4.max(ip6),
		(Ok(state), Err(_)) | (Err(_), Ok(state)) => state,
		(Err(error), Err(_)) => {
			log::debug!("Connectivity of {interface} unavailable: {error}");
			Connectivity::Unknown
		}
	};

	let connection_name = match device.active_connection().await {
		Ok(path) => match at::<ActiveConnectionProxy>(connection, path).await {
			Some(active) => active.id().await.ok(),
			None => None,
		},
		Err(_) => None,
	};

	let link = match device.device_type().await.unwrap_or_default() {
		DEVICE_ETHERNET => Link::Ethernet,
		DEVICE_WIFI => Link::Wifi(wifi(connection, path).await),
		DEVICE_MODEM => Link::Modem(modem(connection, &device).await),
		_ => Link::Other,
	};

	Some(DeviceInfo {
		connectivity,
		connection: connection_name,
		metered: device
			.metered()
			.await
			.map(Metered::from)
			.unwrap_or(Metered::Unknown),
		link,
	})
}

async fn wifi(connection: &zbus::Connection, device: OwnedObjectPath) -> Wifi {
	let Some(wireless) = at::<WirelessProxy>(connection, device).await else {
		return Wifi::default();
	};
	let bitrate_kbps = wireless.bitrate().await.ok().filter(|&rate| rate > 0);

	let access_point = match wireless.active_access_point().await {
		Ok(path) => at::<AccessPointProxy>(connection, path).await,
		Err(_) => None,
	};
	let Some(access_point) = access_point else {
		return Wifi {
			bitrate_kbps,
			..Wifi::default()
		};
	};

	Wifi {
		ssid: access_point
			.ssid()
			.await
			.ok()
			.filter(|ssid| !ssid.is_empty())
			.map(|ssid| String::from_utf8_lossy(&ssid).into_owned()),
		strength: access_point.strength().await.ok(),
		bitrate_kbps,
		frequency_mhz: access_point.frequency().await.ok(),
	}
}

async fn modem(connection: &zbus::Connection, device: &DeviceProxy<'_>) -> Modem {
	let path = device
		.udi()
		.await
		.ok()
		.filter(|udi| udi.starts_with("/org/freedesktop/ModemManager1/"))
		.and_then(|udi| OwnedObjectPath::try_from(udi).ok());
	let Some(path) = path else {
		return Modem::default();
	};

	let (signal, generation) = match at::<MmModemProxy>(connection, path.clone()).await {
		Some(modem) => (
			modem
				.signal_quality()
				.await
				.ok()
				.map(|(quality, _recent)| quality.min(100) as u8),
			modem.access_technologies().await.ok().and_then(generation),
		),
		None => (None, None),
	};
	let operator = match at::<Modem3gppProxy>(connection, path).await {
		Some(modem) => modem
			.operator_name()
			.await
			.ok()
			.filter(|name| !name.is_empty()),
		None => None,
	};

	Modem {
		operator,
		signal,
		generation,
	}
}

/// The newest radio generation among `MMModemAccessTechnology` flags.
fn generation(technologies: u32) -> Option<&'static str> {
	const GSM_TO_EDGE: u32 = 0b1_1110; // GSM, GSM compact, GPRS, EDGE
	const UMTS_TO_EVDO: u32 = 0b11_1111_1110_0000; // UMTS, HSPA family, CDMA 1x, EV-DO
	const LTE: u32 = 1 << 14 | 1 << 16 | 1 << 17; // LTE, LTE Cat-M, NB-IoT
	const NR5G: u32 = 1 << 15;

	[
		(NR5G, "5G"),
		(LTE, "4G"),
		(UMTS_TO_EVDO, "3G"),
		(GSM_TO_EDGE, "2G"),
	]
	.into_iter()
	.find(|(mask, _)| technologies & mask != 0)
	.map(|(_, name)| name)
}

/// A proxy for the object at `path`, or `None` for NetworkManager's null
/// path `/`. Properties are read on demand rather than cached, as caching
/// subscribes to change signals, which isn't worth it for one read.
async fn at<P>(connection: &zbus::Connection, path: OwnedObjectPath) -> Option<P>
where
	P: From<zbus::Proxy<'static>> + zbus::proxy::Defaults,
{
	if path.as_str() == "/" {
		return None;
	}
	zbus::proxy::Builder::<P>::new(connection)
		.path(path)
		.ok()?
		.cache_properties(CacheProperties::No)
		.build()
		.await
		.inspect_err(|error| log::debug!("D-Bus proxy failed: {error}"))
		.ok()
}
