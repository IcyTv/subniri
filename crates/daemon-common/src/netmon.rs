use std::collections::HashMap;

/// Cumulative `(tx_bytes, rx_bytes)` per process (tgid) since the probes were
/// attached. Clients compute rates by diffing consecutive snapshots.
pub type ProcessTraffic = HashMap<u32, (u64, u64)>;

/// Per-process network accounting, served by the privileged `subniri-netmon`
/// helper on the **system** bus. The service is D-Bus activated and exits when
/// idle, so the first call may take a moment while the eBPF probes load.
#[zbus::interface(
	name = "de.icytv.subniri.NetMon",
	proxy(
		default_service = "de.icytv.subniri.NetMon",
		default_path = "/de/icytv/subniri/NetMon",
		gen_blocking = false,
		visibility = "pub"
	)
)]
pub trait NetMon {
	/// Whether the eBPF probes are attached. When false, `Snapshot` fails.
	#[zbus(property(emits_changed_signal = "const"))]
	fn available(&self) -> bool;

	/// TCP/UDP payload bytes per process. Unix sockets are not counted.
	async fn snapshot(&self) -> zbus::fdo::Result<ProcessTraffic>;
}
