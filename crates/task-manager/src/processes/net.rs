//! Per-process network usage, from the privileged `subniri-netmon` helper on
//! the system bus.

use std::{future::Future, time::Instant};

use daemon_common::{NetMonProxy, ProcessTraffic};

#[derive(Debug, Clone)]
pub enum NetError {
	/// The helper isn't installed or can't attach its probes; stop asking.
	Unavailable(String),
	/// A single request failed; try again on the next refresh.
	Transient(String),
}

impl From<zbus::Error> for NetError {
	fn from(error: zbus::Error) -> Self {
		match &error {
			zbus::Error::FDO(fdo)
				if matches!(
					**fdo,
					zbus::fdo::Error::ServiceUnknown(_) | zbus::fdo::Error::NotSupported(_)
				) =>
			{
				Self::Unavailable(error.to_string())
			}
			_ => Self::Transient(error.to_string()),
		}
	}
}

impl From<zbus::fdo::Error> for NetError {
	fn from(error: zbus::fdo::Error) -> Self {
		zbus::Error::from(error).into()
	}
}

pub(super) async fn connect() -> Result<NetMonProxy<'static>, NetError> {
	let connection = zbus::Connection::system().await?;
	// Building the proxy reads its properties, which D-Bus activates the helper.
	let proxy = NetMonProxy::new(&connection).await?;
	if proxy.available().await? {
		Ok(proxy)
	} else {
		Err(NetError::Unavailable("eBPF probes not attached".into()))
	}
}

pub(super) enum Net {
	Connecting,
	Ready(Ready),
	Unavailable,
}

pub(super) struct Ready {
	proxy: NetMonProxy<'static>,
	/// A snapshot request is in flight.
	pending: bool,
	latest: Option<Snapshot>,
	previous: Option<Snapshot>,
}

struct Snapshot {
	at: Instant,
	traffic: ProcessTraffic,
}

/// The outcome of a snapshot request.
pub(super) enum Traffic<'a> {
	/// No new rates yet, e.g. after the first snapshot.
	Unchanged,
	Rates(&'a Ready),
	/// The helper went away; rates are no longer measured.
	Unavailable,
}

impl Net {
	pub fn is_ready(&self) -> bool {
		matches!(self, Self::Ready(_))
	}

	pub fn connected(&mut self, result: Result<NetMonProxy<'static>, NetError>) {
		match result {
			Ok(proxy) => {
				*self = Self::Ready(Ready {
					proxy,
					pending: false,
					latest: None,
					previous: None,
				});
			}
			Err(error) => {
				self.failed(error);
			}
		}
	}

	pub fn request(
		&mut self,
	) -> Option<impl Future<Output = Result<ProcessTraffic, NetError>> + use<>> {
		let Self::Ready(ready) = self else {
			return None;
		};
		if ready.pending {
			return None;
		}
		ready.pending = true;
		let proxy = ready.proxy.clone();
		Some(async move { proxy.snapshot().await.map_err(NetError::from) })
	}

	pub fn received(&mut self, result: Result<ProcessTraffic, NetError>) -> Traffic<'_> {
		if let Self::Ready(ready) = self {
			ready.pending = false;
		}
		let traffic = match result {
			Ok(traffic) => traffic,
			Err(error) => {
				return if self.failed(error) {
					Traffic::Unavailable
				} else {
					Traffic::Unchanged
				};
			}
		};
		let Self::Ready(ready) = self else {
			return Traffic::Unchanged;
		};

		let snapshot = Snapshot {
			at: Instant::now(),
			traffic,
		};
		ready.previous = ready.latest.replace(snapshot);
		if ready.elapsed() > 0.0 {
			Traffic::Rates(ready)
		} else {
			Traffic::Unchanged
		}
	}

	/// Returns whether the helper just became unavailable.
	fn failed(&mut self, error: NetError) -> bool {
		match error {
			NetError::Unavailable(reason) => {
				log::info!("Per-process network usage unavailable: {reason}");
				let was_ready = self.is_ready();
				*self = Self::Unavailable;
				was_ready
			}
			NetError::Transient(reason) => {
				log::debug!("Network snapshot failed: {reason}");
				if matches!(self, Self::Connecting) {
					*self = Self::Unavailable;
				}
				false
			}
		}
	}
}

impl Ready {
	/// Seconds between the last two snapshots, or 0 if there aren't two.
	fn elapsed(&self) -> f64 {
		match (&self.latest, &self.previous) {
			(Some(latest), Some(previous)) => latest.at.duration_since(previous.at).as_secs_f64(),
			_ => 0.0,
		}
	}

	/// Bytes per second `pid` sent + received between the last two snapshots.
	pub fn rate(&self, pid: i32) -> f64 {
		let (Some(latest), Some(previous)) = (&self.latest, &self.previous) else {
			return 0.0;
		};
		let Ok(pid) = u32::try_from(pid) else {
			return 0.0;
		};
		let Some(&(tx, rx)) = latest.traffic.get(&pid) else {
			return 0.0;
		};
		// Entries are dropped when a process exits, so a reused pid starts
		// below its old counters; saturating_sub turns that into 0.
		let (prev_tx, prev_rx) = previous.traffic.get(&pid).copied().unwrap_or((0, 0));
		let delta = tx.saturating_sub(prev_tx) + rx.saturating_sub(prev_rx);
		delta as f64 / self.elapsed()
	}
}
