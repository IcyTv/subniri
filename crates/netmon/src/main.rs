//! `subniri-netmon`: per-process network accounting via eBPF.
//!
//! Runs as a D-Bus activated system service with only `CAP_BPF` and
//! `CAP_PERFMON`. The probes stay attached only while the process lives, and it
//! exits after [`IDLE_TIMEOUT`] without requests, so nothing runs in the kernel
//! when no client is watching.
//!
//! `subniri-netmon --print` skips D-Bus and prints the counters every second,
//! for manual testing (needs the same capabilities, e.g. via `sudo`).

use std::{sync::Arc, time::Duration};

use aya::{
	Btf, Ebpf,
	maps::{HashMap, MapData},
	programs::{BtfTracePoint, FExit},
};
use daemon_common::{NETMON_BUS_NAME, NETMON_OBJECT_PATH, NetMon, NetMonServer, ProcessTraffic};
use netmon_common::{TRAFFIC_MAP, Traffic};
use tokio::sync::Notify;

type Error = Box<dyn std::error::Error>;

const IDLE_TIMEOUT: Duration = Duration::from_secs(30);

/// `(program name in the object, kernel function)` for every `fexit` hook.
const FEXIT_HOOKS: [(&str, &str); 6] = [
	("tcp_sendmsg_exit", "tcp_sendmsg"),
	("tcp_recvmsg_exit", "tcp_recvmsg"),
	("udp_sendmsg_exit", "udp_sendmsg"),
	("udp_recvmsg_exit", "udp_recvmsg"),
	("udpv6_sendmsg_exit", "udpv6_sendmsg"),
	("udpv6_recvmsg_exit", "udpv6_recvmsg"),
];
const EXIT_TRACEPOINT: (&str, &str) = ("sched_process_exit", "sched_process_exit");

/// Loaded and attached probes. Dropping this detaches everything.
struct Probes {
	// Owns the programs and their links; must outlive `traffic`'s usefulness.
	_ebpf: Ebpf,
	traffic: HashMap<MapData, u32, Traffic>,
}

impl Probes {
	fn load() -> Result<Self, Error> {
		let mut ebpf = Ebpf::load(aya::include_bytes_aligned!(env!("SUBNIRI_NETMON_BPF")))?;
		let btf = Btf::from_sys_fs()?;

		let mut attached = 0;
		for (program, function) in FEXIT_HOOKS {
			match attach_fexit(&mut ebpf, program, function, &btf) {
				Ok(()) => attached += 1,
				// Partial data beats none, e.g. if a kernel inlines one hook.
				Err(error) => log::warn!("Failed to attach fexit/{function}: {error}"),
			}
		}
		if attached == 0 {
			return Err("no network hook could be attached".into());
		}

		// Without this, entries of exited processes linger until LRU eviction.
		let (program, tracepoint) = EXIT_TRACEPOINT;
		if let Err(error) = attach_tracepoint(&mut ebpf, program, tracepoint, &btf) {
			log::warn!("Failed to attach tp_btf/{tracepoint}: {error}");
		}

		let map = ebpf
			.take_map(TRAFFIC_MAP)
			.ok_or("eBPF object has no TRAFFIC map")?;
		let traffic = HashMap::try_from(map)?;
		log::info!("Attached {attached}/{} network hooks", FEXIT_HOOKS.len());
		Ok(Self {
			_ebpf: ebpf,
			traffic,
		})
	}

	fn snapshot(&self) -> ProcessTraffic {
		// Entries can be removed while iterating (process exit); skip those.
		self.traffic
			.iter()
			.filter_map(Result::ok)
			.map(|(tgid, traffic)| (tgid, (traffic.tx, traffic.rx)))
			.collect()
	}
}

fn attach_fexit(ebpf: &mut Ebpf, program: &str, function: &str, btf: &Btf) -> Result<(), Error> {
	let program: &mut FExit = ebpf
		.program_mut(program)
		.ok_or_else(|| format!("missing program {program}"))?
		.try_into()?;
	program.load(function, btf)?;
	program.attach()?;
	Ok(())
}

fn attach_tracepoint(
	ebpf: &mut Ebpf, program: &str, tracepoint: &str, btf: &Btf,
) -> Result<(), Error> {
	let program: &mut BtfTracePoint = ebpf
		.program_mut(program)
		.ok_or_else(|| format!("missing program {program}"))?
		.try_into()?;
	program.load(tracepoint, btf)?;
	program.attach()?;
	Ok(())
}

struct NetMonService {
	probes: Option<Probes>,
	activity: Arc<Notify>,
}

impl NetMon for NetMonService {
	fn available(&self) -> bool {
		self.probes.is_some()
	}

	async fn snapshot(&self) -> zbus::fdo::Result<ProcessTraffic> {
		self.activity.notify_one();
		self.probes.as_ref().map(Probes::snapshot).ok_or_else(|| {
			zbus::fdo::Error::NotSupported("eBPF probes could not be attached".into())
		})
	}
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Error> {
	log::init!("netmon")?;

	if std::env::args().nth(1).as_deref() == Some("--print") {
		return print_loop(Probes::load()?).await;
	}

	// Still serve when loading fails: clients then see `Available = false`
	// instead of re-activating the service on every poll.
	let probes = Probes::load()
		.inspect_err(|error| log::error!("Network accounting unavailable: {error}"))
		.ok();

	let activity = Arc::new(Notify::new());
	let service = NetMonService {
		probes,
		activity: activity.clone(),
	};
	let _connection = zbus::connection::Builder::system()?
		.serve_at(NETMON_OBJECT_PATH, NetMonServer(service))?
		.name(NETMON_BUS_NAME)?
		.build()
		.await?;

	loop {
		tokio::select! {
			() = activity.notified() => {}
			() = tokio::time::sleep(IDLE_TIMEOUT) => {
				log::info!("Idle for {}s, exiting", IDLE_TIMEOUT.as_secs());
				break;
			}
			_ = tokio::signal::ctrl_c() => break,
		}
	}
	Ok(())
}

async fn print_loop(probes: Probes) -> Result<(), Error> {
	let mut interval = tokio::time::interval(Duration::from_secs(1));
	loop {
		tokio::select! {
			_ = interval.tick() => {}
			_ = tokio::signal::ctrl_c() => return Ok(()),
		}
		let mut entries: Vec<_> = probes.snapshot().into_iter().collect();
		entries.sort_by_key(|(_, (tx, rx))| std::cmp::Reverse(tx + rx));
		println!("{:>8} {:>14} {:>14}", "PID", "TX", "RX");
		for (tgid, (tx, rx)) in entries.iter().take(15) {
			println!("{tgid:>8} {tx:>14} {rx:>14}");
		}
		println!();
	}
}
