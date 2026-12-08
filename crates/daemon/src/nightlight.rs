use std::{
	fs::{File, OpenOptions},
	future::Future,
	os::fd::OwnedFd,
	path::Path,
	pin::Pin,
	sync::Arc,
	time::Duration,
};

use chrono::Timelike;
use config::NightlightSetting;
use daemon_common::{Nightlight, NightlightServer};
use rustix::fs::{FlockOperation, MemfdFlags, flock, memfd_create};
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::{MissedTickBehavior, Sleep};
use tokio_cron_scheduler::{Job, JobScheduler};
use wayrs_client::{
	Connection,
	global::GlobalExt,
	protocol::{
		wl_output::WlOutput,
		wl_registry::{self, GlobalArgs},
	},
};
use wayrs_protocols::wlr_gamma_control_unstable_v1::{
	ZwlrGammaControlManagerV1, ZwlrGammaControlV1, zwlr_gamma_control_v1::Event,
};
use zbus::object_server::SignalEmitter;

use crate::{NIGHTLIGHT_OBJECT_PATH, NightlightPreset};

const GAMMA_CONTROL_LOCK_FILE: &str = "subniri-nightlight-gamma.lock";
const GAMMA_CONTROL_LOCK_RETRY: Duration = Duration::from_secs(1);

pub async fn run<F>(
	connection: zbus::Connection, config: config::Nightlight, shutdown_signal: F,
) -> Result<(), Box<dyn std::error::Error>>
where
	F: Future<Output = Result<(), Box<dyn std::error::Error>>>,
{
	tokio::pin!(shutdown_signal);
	let emitter = SignalEmitter::new(&connection, NIGHTLIGHT_OBJECT_PATH)?.to_owned();
	let service = tokio::select! {
		result = NightlightDbus::new(config.clone(), emitter) => result?,
		result = &mut shutdown_signal => {
			result?;
			return Ok(());
		}
	};
	let added = connection
		.object_server()
		.at(NIGHTLIGHT_OBJECT_PATH, NightlightServer(service.clone()))
		.await?;
	if !added {
		return Err("nightlight D-Bus interface is already registered".into());
	}

	let runtime_result = async {
		let mut sched = if config.enabled {
			activate_current_preset(service.clone(), &config).await;
			let sched = schedule_presets(service.clone(), &config).await?;
			sched.start().await?;
			Some(sched)
		} else {
			log::info!("Nightlight is disabled in config");
			None
		};
		let mut preset_reconciler = config
			.enabled
			.then(|| start_preset_reconciler(service.clone(), config.clone()));

		let result =
			wait_for_runtime_exit(&service, &mut preset_reconciler, &mut shutdown_signal).await;

		if let Some(reconciler) = preset_reconciler.take() {
			reconciler.abort();
			let _ = reconciler.await;
		}
		service.shutdown().await;
		if let Some(sched) = &mut sched {
			sched.shutdown().await?;
		}
		result
	}
	.await;

	let remove_result = connection
		.object_server()
		.remove::<NightlightServer<NightlightDbus>, _>(NIGHTLIGHT_OBJECT_PATH)
		.await;
	if let Err(error) = remove_result {
		if runtime_result.is_ok() {
			return Err(error.into());
		}
		log::error!("Failed to unregister nightlight D-Bus interface: {error}");
	}

	runtime_result
}

async fn wait_for_runtime_exit<F>(
	service: &NightlightDbus, reconciler: &mut Option<JoinHandle<()>>, shutdown: F,
) -> Result<(), Box<dyn std::error::Error>>
where
	F: Future<Output = Result<(), Box<dyn std::error::Error>>>,
{
	tokio::select! {
		biased;
		result = shutdown => result,
		() = async {
			if let Some(controller) = &service.inner.controller {
				// The receiver is owned by the worker. Error, normal exit and
				// panic all close it, unlike the outer D-Bus service future.
				controller.command_tx.closed().await;
			} else {
				std::future::pending().await
			}
		} => Err("nightlight controller stopped unexpectedly".into()),
		result = async {
			if let Some(task) = reconciler.as_mut() {
				let result = task.await;
				// A JoinHandle cannot be polled again after completion. Taking
				// it here also leaves cancellation safe while it is pending.
				reconciler.take();
				result?;
				Err("nightlight preset reconciler stopped unexpectedly".into())
			} else {
				std::future::pending().await
			}
		} => result,
	}
}

async fn activate_current_preset(service: NightlightDbus, config: &config::Nightlight) {
	let preset = current_preset(config);
	if let Err(error) = apply_configured_preset(&service, config, preset).await {
		log::warn!("Error activating startup {preset:?} preset: {error}");
	}
}

fn start_preset_reconciler(service: NightlightDbus, config: config::Nightlight) -> JoinHandle<()> {
	tokio::spawn(async move {
		let mut last_preset = current_preset(&config);
		let mut interval = tokio::time::interval(Duration::from_mins(1));
		interval.set_missed_tick_behavior(MissedTickBehavior::Skip);

		loop {
			interval.tick().await;
			if service.is_suspended().await {
				continue;
			}

			let preset = current_preset(&config);
			if preset == last_preset {
				continue;
			}

			log::info!("Reconciling nightlight preset after time boundary: {preset:?}");
			if let Err(error) = apply_configured_preset(&service, &config, preset).await {
				log::warn!("Error reconciling {preset:?} preset: {error}");
				continue;
			}

			last_preset = preset;
		}
	})
}

async fn apply_configured_preset(
	service: &NightlightDbus, config: &config::Nightlight, preset: NightlightPreset,
) -> zbus::fdo::Result<DesiredState> {
	let NightlightSetting {
		brightness,
		temperature,
	} = preset_setting(config, preset);

	service.apply_preset(preset, brightness, temperature).await
}

fn preset_setting(config: &config::Nightlight, preset: NightlightPreset) -> NightlightSetting {
	match preset {
		NightlightPreset::Day => config.day.clone(),
		NightlightPreset::Night => config.night.clone(),
		NightlightPreset::Custom => unreachable!("custom preset has no configured schedule"),
	}
}

fn current_preset(config: &config::Nightlight) -> NightlightPreset {
	let now = chrono::Local::now().time();
	let now = now.num_seconds_from_midnight();
	let Some((dawn, dusk)) = configured_schedule_times(config) else {
		log::warn!("Nightlight schedule is missing dawn or dusk, using day preset");
		return NightlightPreset::Day;
	};
	let dawn = seconds_since_midnight(dawn);
	let dusk = seconds_since_midnight(dusk);

	let is_day = if dawn <= dusk {
		now >= dawn && now < dusk
	} else {
		now >= dawn || now < dusk
	};

	if is_day {
		NightlightPreset::Day
	} else {
		NightlightPreset::Night
	}
}

#[allow(clippy::cast_sign_loss)]
fn seconds_since_midnight(time: jiff::civil::Time) -> u32 {
	(time.hour() as u32 * 60 * 60) + (time.minute() as u32 * 60) + time.second() as u32
}

async fn schedule_presets(
	service: NightlightDbus, config: &config::Nightlight,
) -> Result<JobScheduler, Box<dyn std::error::Error>> {
	let mut sched = JobScheduler::new().await?;

	let Some((dawn, dusk)) = configured_schedule_times(config) else {
		log::warn!("Nightlight schedule is missing dawn or dusk, not scheduling preset changes");
		return Ok(sched);
	};

	let dawn = time_cron(dawn);
	let dusk = time_cron(dusk);

	sched
		.add(Job::new_async_tz(dawn, chrono::Local, {
			let service = service.clone();
			let NightlightSetting {
				brightness,
				temperature,
			} = config.day;
			move |_uuid, _l| {
				let service = service.clone();
				Box::pin(async move {
					if service.is_suspended().await {
						log::info!("Skipping dawn preset while nightlight is suspended");
						return;
					}

					log::info!("Dawn");
					if let Err(e) = service
						.apply_preset(NightlightPreset::Day, brightness, temperature)
						.await
					{
						log::warn!("Error activating day preset: {e}");
					}
				})
			}
		})?)
		.await?;

	sched
		.add(Job::new_async_tz(dusk, chrono::Local, {
			let service = service.clone();
			let NightlightSetting {
				brightness,
				temperature,
			} = config.night;
			move |_uuid, _l| {
				let service = service.clone();
				Box::pin(async move {
					if service.is_suspended().await {
						log::info!("Skipping dusk preset while nightlight is suspended");
						return;
					}

					log::info!("Dusk");
					if let Err(e) = service
						.apply_preset(NightlightPreset::Night, brightness, temperature)
						.await
					{
						log::warn!("Error activating night preset: {e}");
					}
				})
			}
		})?)
		.await?;

	let ttn = sched.time_till_next_job().await?;
	log::info!("Time till next job in scheduler: {ttn:?}");

	Ok(sched)
}

fn time_cron(time: jiff::civil::Time) -> String {
	let sec = time.second();
	let min = time.minute();
	let hour = time.hour();

	format!("{sec} {min} {hour} * * *")
}

fn configured_schedule_times(
	config: &config::Nightlight,
) -> Option<(jiff::civil::Time, jiff::civil::Time)> {
	Some((config.dawn?, config.dusk?))
}

#[derive(Clone)]
struct NightlightDbus {
	inner: Arc<NightlightDbusInner>,
}

struct NightlightDbusInner {
	emitter: SignalEmitter<'static>,
	available: bool,
	config: config::Nightlight,
	controller: Option<NightlightController>,
	state: Mutex<DesiredState>,
	suspension: Mutex<SuspensionState>,
}

#[derive(Default)]
struct SuspensionState {
	active: bool,
	generation: u64,
}

impl NightlightDbus {
	async fn new(
		config: config::Nightlight, emitter: SignalEmitter<'static>,
	) -> Result<Self, Box<dyn std::error::Error>> {
		let controller = if config.enabled {
			Some(NightlightController::spawn(Duration::from_millis(config.debounce_ms)).await?)
		} else {
			None
		};

		Ok(Self {
			inner: Arc::new(NightlightDbusInner {
				emitter,
				available: config.enabled,
				config,
				controller,
				state: Mutex::new(DesiredState::default()),
				suspension: Mutex::new(SuspensionState::default()),
			}),
		})
	}

	async fn shutdown(&self) {
		if let Some(controller) = &self.inner.controller {
			controller.shutdown().await;
		}
	}

	fn unavailable_error() -> zbus::fdo::Error {
		zbus::fdo::Error::Failed("Nightlight is not enabled. Enable it in the config.".into())
	}

	async fn apply_state(&self, state: DesiredState) -> zbus::fdo::Result<DesiredState> {
		let Some(controller) = &self.inner.controller else {
			return Err(Self::unavailable_error());
		};

		controller
			.set_state(state)
			.await
			.map_err(|error| zbus::fdo::Error::Failed(error.to_string()))?;

		*self.inner.state.lock().await = state;
		// Scheduled changes must notify clients just like D-Bus writes.
		self.emit_state_properties_changed().await?;

		Ok(state)
	}

	#[allow(clippy::cast_possible_truncation)]
	async fn apply_preset(
		&self, preset: NightlightPreset, brightness: f64, temperature: u32,
	) -> zbus::fdo::Result<DesiredState> {
		let state = DesiredState {
			active: true,
			brightness: brightness as f32,
			temperature,
			preset,
		};

		self.apply_state(state).await
	}

	async fn apply_configured_preset(
		&self, preset: NightlightPreset,
	) -> zbus::fdo::Result<DesiredState> {
		let NightlightSetting {
			brightness,
			temperature,
		} = preset_setting(&self.inner.config, preset);

		self.apply_preset(preset, brightness, temperature).await
	}

	async fn begin_suspension(&self) -> u64 {
		let mut suspension = self.inner.suspension.lock().await;
		suspension.active = true;
		suspension.generation = suspension.generation.wrapping_add(1);
		suspension.generation
	}

	async fn end_suspension(&self, generation: u64) -> bool {
		let mut suspension = self.inner.suspension.lock().await;
		if !suspension.active || suspension.generation != generation {
			return false;
		}

		suspension.active = false;
		true
	}

	async fn cancel_suspension(&self) -> bool {
		let mut suspension = self.inner.suspension.lock().await;
		if !suspension.active {
			return false;
		}

		suspension.active = false;
		suspension.generation = suspension.generation.wrapping_add(1);
		true
	}

	async fn is_suspended(&self) -> bool {
		self.inner.suspension.lock().await.active
	}

	async fn emit_state_properties_changed(&self) -> zbus::fdo::Result<()> {
		zbus::fdo::Properties::properties_changed(
			&self.inner.emitter,
			zbus::names::InterfaceName::from_static_str_checked(
				daemon_common::NightlightProperties::INTERFACE_NAME,
			),
			std::collections::HashMap::new(),
			std::borrow::Cow::Borrowed(daemon_common::NightlightProperties::MUTABLE_PROPERTY_NAMES),
		)
		.await
		.map_err(|error| zbus::fdo::Error::Failed(error.to_string()))
	}

	async fn restore_scheduled_preset(&self) -> zbus::fdo::Result<()> {
		let preset = current_preset(&self.inner.config);
		self.apply_configured_preset(preset).await?;
		Ok(())
	}

	async fn state(&self) -> DesiredState {
		*self.inner.state.lock().await
	}

	async fn dbus_state(&self) -> NightlightStateTuple {
		self.state().await.to_dbus(self.inner.available)
	}
}

type NightlightStateTuple = (bool, bool, f64, u32, String);

impl Nightlight for NightlightDbus {
	fn available(&self) -> bool {
		self.inner.available
	}

	async fn enabled(&self) -> bool {
		self.state().await.active
	}

	async fn set_enabled(
		&self, enabled: bool, _emitter: SignalEmitter<'_>,
	) -> zbus::fdo::Result<()> {
		let mut state = self.state().await;
		state.active = enabled;
		self.apply_state(state).await?;
		Ok(())
	}

	async fn brightness(&self) -> f64 {
		f64::from(self.state().await.brightness)
	}

	#[allow(clippy::cast_possible_truncation)]
	async fn set_brightness(
		&self, brightness: f64, _emitter: SignalEmitter<'_>,
	) -> zbus::fdo::Result<()> {
		let mut state = self.state().await;
		state.active = true;
		state.brightness = brightness as f32;
		state.preset = NightlightPreset::Custom;
		self.apply_state(state).await?;
		Ok(())
	}

	async fn temperature(&self) -> u32 {
		self.state().await.temperature
	}

	async fn set_temperature(
		&self, temperature: u32, _emitter: SignalEmitter<'_>,
	) -> zbus::fdo::Result<()> {
		let mut state = self.state().await;
		state.active = true;
		state.temperature = temperature;
		state.preset = NightlightPreset::Custom;
		self.apply_state(state).await?;
		Ok(())
	}

	async fn preset(&self) -> String {
		self.state().await.preset.as_str().to_string()
	}

	async fn set_preset(&self, preset: &str, _emitter: SignalEmitter<'_>) -> zbus::fdo::Result<()> {
		let preset = NightlightPreset::parse(preset)?;
		let NightlightSetting {
			brightness,
			temperature,
		} = match preset {
			NightlightPreset::Day => self.inner.config.day.clone(),
			NightlightPreset::Night => self.inner.config.night.clone(),
			NightlightPreset::Custom => {
				return Err(zbus::fdo::Error::InvalidArgs(
					"custom is not a settable preset".into(),
				));
			}
		};

		self.apply_preset(preset, brightness, temperature).await?;
		Ok(())
	}

	async fn state(&self) -> NightlightStateTuple {
		self.dbus_state().await
	}

	async fn toggle(&self, _emitter: SignalEmitter<'_>) -> zbus::fdo::Result<()> {
		let mut state = self.state().await;
		state.active = !state.active;
		self.apply_state(state).await?;
		Ok(())
	}

	async fn suspend(
		&self, duration_secs: u64, _emitter: SignalEmitter<'_>,
	) -> zbus::fdo::Result<()> {
		let generation = self.begin_suspension().await;
		self.apply_configured_preset(NightlightPreset::Day).await?;

		let service = self.clone();
		tokio::spawn(async move {
			tokio::time::sleep(Duration::from_secs(duration_secs)).await;
			if !service.end_suspension(generation).await {
				return;
			}

			let preset = current_preset(&service.inner.config);
			log::info!("Restoring nightlight preset after suspension: {preset:?}");
			if let Err(error) = service.restore_scheduled_preset().await {
				log::warn!("Error restoring {preset:?} preset after suspension: {error}");
			}
		});

		Ok(())
	}

	async fn unsuspend(&self, _emitter: SignalEmitter<'_>) -> zbus::fdo::Result<()> {
		if !self.cancel_suspension().await {
			return Ok(());
		}

		let preset = current_preset(&self.inner.config);
		log::info!("Restoring nightlight preset after manual unsuspend: {preset:?}");
		self.restore_scheduled_preset().await
	}
}

struct NightlightController {
	command_tx: mpsc::Sender<Command>,
}

impl NightlightController {
	async fn spawn(debounce: Duration) -> Result<Self, Box<dyn std::error::Error>> {
		let lock = GammaControlLock::acquire().await?;
		let controller = NightlightControllerTask::new(debounce, lock).await?;
		let (command_tx, command_rx) = mpsc::channel(8);

		tokio::spawn(async move {
			if let Err(error) = controller.run(command_rx).await {
				log::error!("nightlight controller stopped: {error}");
			}
		});

		Ok(Self { command_tx })
	}

	async fn shutdown(&self) {
		let _ = self.command_tx.send(Command::Shutdown).await;
	}

	async fn set_state(
		&self, state: DesiredState,
	) -> Result<DesiredState, Box<dyn std::error::Error>> {
		let (response_tx, response_rx) = oneshot::channel();

		self.command_tx
			.send(Command::SetState { state, response_tx })
			.await
			.map_err(|_| std::io::Error::other("nightlight controller has stopped"))?;

		Ok(response_rx
			.await
			.map_err(|_| std::io::Error::other("nightlight controller has stopped"))??)
	}
}

struct GammaControlLock {
	_file: File,
}

impl GammaControlLock {
	async fn acquire() -> std::io::Result<Self> {
		let runtime_dir = dirs::runtime_dir().ok_or_else(|| {
			std::io::Error::new(
				std::io::ErrorKind::NotFound,
				"XDG runtime directory is unavailable",
			)
		})?;
		let path = runtime_dir.join(GAMMA_CONTROL_LOCK_FILE);
		let mut waiting = false;

		loop {
			if let Some(lock) = Self::try_acquire(&path)? {
				if waiting {
					log::info!("Acquired nightlight gamma control lock");
				}
				return Ok(lock);
			}

			if !waiting {
				log::info!("Gamma control is owned by another daemon; waiting to take over");
				waiting = true;
			}
			tokio::time::sleep(GAMMA_CONTROL_LOCK_RETRY).await;
		}
	}

	fn try_acquire(path: &Path) -> std::io::Result<Option<Self>> {
		let file = OpenOptions::new()
			.read(true)
			.write(true)
			.create(true)
			.truncate(false)
			.open(path)?;

		match flock(&file, FlockOperation::NonBlockingLockExclusive) {
			Ok(()) => Ok(Some(Self { _file: file })),
			Err(error) if error == rustix::io::Errno::WOULDBLOCK => Ok(None),
			Err(error) => Err(error.into()),
		}
	}
}

enum Command {
	SetState {
		state: DesiredState,
		response_tx: oneshot::Sender<std::io::Result<DesiredState>>,
	},
	Shutdown,
}

#[derive(Default)]
struct CallbackState {
	events: Vec<WaylandEvent>,
}

enum WaylandEvent {
	OutputAdded(GlobalArgs),
	OutputRemoved(u32),
	GammaSize {
		control: ZwlrGammaControlV1,
		size: u32,
	},
	GammaFailed(ZwlrGammaControlV1),
}

#[derive(Clone, Copy)]
pub struct GammaSetting {
	pub brightness: f32,
	pub temperature: u32,
}

#[derive(Clone, Copy)]
struct DesiredState {
	active: bool,
	brightness: f32,
	temperature: u32,
	preset: NightlightPreset,
}

impl Default for DesiredState {
	fn default() -> Self {
		Self {
			active: false,
			brightness: 1.0,
			temperature: 6500,
			preset: NightlightPreset::Day,
		}
	}
}

impl DesiredState {
	fn setting(self) -> GammaSetting {
		GammaSetting {
			brightness: self.brightness,
			temperature: self.temperature,
		}
	}

	fn to_dbus(self, available: bool) -> NightlightStateTuple {
		(
			self.active,
			available,
			f64::from(self.brightness),
			self.temperature,
			self.preset.as_str().to_string(),
		)
	}
}

struct OutputGamma {
	global_name: u32,
	output: WlOutput,
	control: ZwlrGammaControlV1,
	size: Option<u32>,
}

struct NightlightControllerTask {
	_lock: GammaControlLock,
	connection: Connection<CallbackState>,
	gamma_mgr: ZwlrGammaControlManagerV1,
	outputs: Vec<OutputGamma>,
	state: DesiredState,
	debounce: Duration,
	pending_apply: Option<Pin<Box<Sleep>>>,
}

impl NightlightControllerTask {
	async fn new(
		debounce: Duration, lock: GammaControlLock,
	) -> Result<Self, Box<dyn std::error::Error>> {
		let mut connection = Connection::<CallbackState>::connect()?;
		connection.async_roundtrip().await?;

		let gamma_mgr: ZwlrGammaControlManagerV1 = connection.bind_singleton(1..=1)?;
		connection.add_registry_cb(|_connection, state, event| match event {
			wl_registry::Event::Global(global) if global.is::<WlOutput>() => {
				state.events.push(WaylandEvent::OutputAdded(global.clone()));
			}
			wl_registry::Event::GlobalRemove(name) => {
				state.events.push(WaylandEvent::OutputRemoved(*name));
			}
			wl_registry::Event::Global(_) => {}
		});

		let mut controller = Self {
			_lock: lock,
			connection,
			gamma_mgr,
			outputs: Vec::new(),
			state: DesiredState::default(),
			debounce,
			pending_apply: None,
		};
		let output_globals = controller
			.connection
			.globals()
			.iter()
			.filter(|g| g.is::<WlOutput>())
			.cloned()
			.collect::<Vec<_>>();

		for global in &output_globals {
			controller.add_output(global)?;
		}

		controller.connection.async_roundtrip().await?;
		controller.dispatch_and_process_events().await?;

		Ok(controller)
	}

	async fn run(mut self, mut command_rx: mpsc::Receiver<Command>) -> std::io::Result<()> {
		loop {
			if let Some(pending_apply) = &mut self.pending_apply {
				tokio::select! {
					command = command_rx.recv() => {
						match command {
							Some(command) => {
								if self.handle_command(command) {
									return Ok(());
								}
							}
							None => return Ok(()),
						}
					}
					result = self.connection.async_recv_events() => {
						result?;
						self.dispatch_and_process_events().await?;
					}
					() = pending_apply.as_mut() => {
						self.pending_apply = None;
						self.apply_state()?;
						self.connection.async_flush().await?;
					}
				}
			} else {
				tokio::select! {
					command = command_rx.recv() => {
						match command {
							Some(command) => {
								if self.handle_command(command) {
									return Ok(());
								}
							}
							None => return Ok(()),
						}
					}
					result = self.connection.async_recv_events() => {
						result?;
						self.dispatch_and_process_events().await?;
					}
				}
			}
		}
	}

	fn schedule_apply(&mut self) {
		self.pending_apply = Some(Box::pin(tokio::time::sleep(self.debounce)));
	}

	fn handle_command(&mut self, command: Command) -> bool {
		match command {
			Command::SetState { state, response_tx } => {
				let result = self.set_state(state);
				let _ = response_tx.send(Ok(result));
				false
			}
			Command::Shutdown => true,
		}
	}

	fn set_state(&mut self, state: DesiredState) -> DesiredState {
		self.state = state;
		self.schedule_apply();
		self.state
	}

	fn apply_state(&mut self) -> std::io::Result<()> {
		let setting = if self.state.active {
			self.state.setting()
		} else {
			GammaSetting {
				brightness: 1.0,
				temperature: 6500,
			}
		};

		for output in &self.outputs {
			if let Some(size) = output.size {
				Self::set_gamma_for_control(
					&mut self.connection,
					output.control,
					size,
					setting.brightness,
					setting.temperature,
				)?;
			}
		}

		Ok(())
	}

	fn add_output(&mut self, global: &GlobalArgs) -> std::io::Result<()> {
		if self.outputs.iter().any(|o| o.global_name == global.name) {
			return Ok(());
		}

		let output: WlOutput = global
			.bind(&mut self.connection, 1..=4)
			.map_err(|error| std::io::Error::other(format!("failed to bind output: {error}")))?;
		let control = Self::create_control(&mut self.connection, self.gamma_mgr, output);

		self.outputs.push(OutputGamma {
			global_name: global.name,
			output,
			control,
			size: None,
		});

		Ok(())
	}

	fn create_control(
		connection: &mut Connection<CallbackState>, gamma_mgr: ZwlrGammaControlManagerV1,
		output: WlOutput,
	) -> ZwlrGammaControlV1 {
		let control = gamma_mgr.get_gamma_control(connection, output);

		connection.set_callback_for(control, |ctx| match ctx.event {
			Event::GammaSize(size) => ctx.state.events.push(WaylandEvent::GammaSize {
				control: ctx.proxy,
				size,
			}),
			Event::Failed => ctx.state.events.push(WaylandEvent::GammaFailed(ctx.proxy)),
			_ => {}
		});

		control
	}

	async fn dispatch_and_process_events(&mut self) -> std::io::Result<()> {
		let mut state = CallbackState::default();
		self.connection.dispatch_events(&mut state);

		for event in state.events {
			match event {
				WaylandEvent::OutputAdded(global) => {
					log::debug!("gamma output added: {}", global.name);
					self.add_output(&global)?;
					self.connection.async_flush().await?;
				}
				WaylandEvent::OutputRemoved(name) => {
					log::debug!("gamma output removed: {name}");
					self.remove_output(name);
					self.connection.async_flush().await?;
				}
				WaylandEvent::GammaSize { control, size } => {
					if let Some(output) = self.outputs.iter_mut().find(|o| o.control == control) {
						log::debug!(
							"got gamma ramp size {} for output {}",
							size,
							output.global_name
						);
						output.size = Some(size);
					}

					self.schedule_apply();
				}
				WaylandEvent::GammaFailed(control) => {
					log::warn!("gamma control failed: {control:?}");
					self.recreate_control(control);
					self.connection.async_flush().await?;
				}
			}
		}

		Ok(())
	}

	fn remove_output(&mut self, global_name: u32) {
		if let Some(index) = self
			.outputs
			.iter()
			.position(|o| o.global_name == global_name)
		{
			let output = self.outputs.remove(index);
			output.control.destroy(&mut self.connection);
			output.output.release(&mut self.connection);
		}
	}

	fn recreate_control(&mut self, control: ZwlrGammaControlV1) {
		if let Some(output) = self.outputs.iter_mut().find(|o| o.control == control) {
			output.control.destroy(&mut self.connection);
			output.control =
				Self::create_control(&mut self.connection, self.gamma_mgr, output.output);
			output.size = None;
		}
	}

	fn set_gamma_for_control(
		connection: &mut Connection<CallbackState>, controls: ZwlrGammaControlV1, size: u32,
		brightness: f32, temperature: u32,
	) -> std::io::Result<()> {
		if size < 2 {
			return Err(std::io::Error::other("invalid gamma ramp size"));
		}

		let (r, g, b) = temperature_to_rgb_normalized(temperature);

		let fd = memfd_create("gamma-lut", MemfdFlags::empty())?;

		let file = std::fs::File::from(fd);

		file.set_len(u64::from(size) * 3 * 2)?;

		let mut mmap = unsafe { memmap2::MmapMut::map_mut(&file)? };

		let mut idx = 0;

		let mut push_col = |channel: f32| -> std::io::Result<()> {
			for i in 0..size {
				let x = i as f32 / (size - 1) as f32;
				#[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
				let wchar =
					(x * channel * brightness * f32::from(u16::MAX)).clamp(0.0, 65535.0) as u16;
				let bytes = wchar.to_ne_bytes();
				let Some(slot) = mmap.get_mut(idx..idx + 2) else {
					return Err(std::io::Error::other("gamma LUT mmap is too small"));
				};
				slot.copy_from_slice(&bytes);

				idx += 2;
			}

			Ok(())
		};

		push_col(r)?;
		push_col(g)?;
		push_col(b)?;

		controls.set_gamma(connection, OwnedFd::from(file));

		Ok(())
	}
}

impl Drop for NightlightControllerTask {
	fn drop(&mut self) {
		for output in self.outputs.drain(..) {
			output.control.destroy(&mut self.connection);
			output.output.release(&mut self.connection);
		}

		self.gamma_mgr.destroy(&mut self.connection);

		let _ = self.connection.flush(wayrs_client::IoMode::Blocking);
	}
}

fn temperature_to_rgb_normalized(temperature: u32) -> (f32, f32, f32) {
	let rgb = raw_temperature_to_rgb(temperature);
	let white = raw_temperature_to_rgb(6500);

	(
		(rgb.0 / white.0).clamp(0.0, 1.0),
		(rgb.1 / white.1).clamp(0.0, 1.0),
		(rgb.2 / white.2).clamp(0.0, 1.0),
	)
}

fn raw_temperature_to_rgb(temperature: u32) -> (f32, f32, f32) {
	debug_assert!((1000..=40_000).contains(&temperature));

	let t = temperature as f32 / 100.0;

	let r = if t <= 66.0 {
		255.0
	} else {
		329.698_73 * (t - 60.0).powf(-0.133_204_76)
	};

	let g = if t <= 66.0 {
		99.470_8 * t.ln() - 161.119_57
	} else {
		288.122_16 * (t - 60.0).powf(-0.075_514_846)
	};

	let b = if t >= 66.0 {
		255.0
	} else if t <= 19.0 {
		0.0
	} else {
		138.517_73 * (t - 10.0).ln() - 305.044_8
	};

	let r = r.clamp(0.0, 255.0) / 255.0;
	let g = g.clamp(0.0, 255.0) / 255.0;
	let b = b.clamp(0.0, 255.0) / 255.0;

	(r, g, b)
}

#[cfg(test)]
mod tests {
	use super::GammaControlLock;
	use futures::StreamExt;

	async fn test_connections() -> (zbus::Connection, zbus::Connection) {
		let (server_socket, client_socket) = tokio::net::UnixStream::pair().unwrap();
		let server = zbus::connection::Builder::unix_stream(server_socket)
			.p2p()
			.server(zbus::Guid::generate())
			.unwrap()
			.build();
		let client = zbus::connection::Builder::unix_stream(client_socket)
			.p2p()
			.build();
		let (server, client) = tokio::join!(server, client);
		(server.unwrap(), client.unwrap())
	}

	fn test_emitter(connection: &zbus::Connection) -> super::SignalEmitter<'static> {
		super::SignalEmitter::new(connection, super::NIGHTLIGHT_OBJECT_PATH)
			.unwrap()
			.to_owned()
	}

	#[tokio::test]
	async fn scheduled_presets_reach_bar_property_streams() {
		let (server, client) = test_connections().await;

		// Acknowledge gamma commands without touching Wayland or the running desktop.
		let (command_tx, mut command_rx) = tokio::sync::mpsc::channel(8);
		let controller = tokio::spawn(async move {
			while let Some(super::Command::SetState { state, response_tx }) =
				command_rx.recv().await
			{
				assert!(response_tx.send(Ok(state)).is_ok());
			}
		});
		let config = config::Nightlight::default();
		let service = super::NightlightDbus {
			inner: std::sync::Arc::new(super::NightlightDbusInner {
				emitter: test_emitter(&server),
				available: true,
				config: config.clone(),
				controller: Some(super::NightlightController { command_tx }),
				state: Default::default(),
				suspension: Default::default(),
			}),
		};
		server
			.object_server()
			.at(
				super::NIGHTLIGHT_OBJECT_PATH,
				super::NightlightServer(service.clone()),
			)
			.await
			.unwrap();
		let proxy = daemon_common::NightlightProxy::new(&client).await.unwrap();
		let mut enabled = proxy.receive_enabled_changed().await;
		let mut preset = proxy.receive_preset_changed().await;
		let mut temperature = proxy.receive_temperature_changed().await;
		let mut brightness = proxy.receive_brightness_changed().await;
		let mut state = proxy.receive_state_changed().await;

		// Consume initial values, just as the bar does when its subscription starts.
		let initial = async {
			enabled.next().await.unwrap().get().await.unwrap();
			preset.next().await.unwrap().get().await.unwrap();
			temperature.next().await.unwrap().get().await.unwrap();
			brightness.next().await.unwrap().get().await.unwrap();
			state.next().await.unwrap().get().await.unwrap();
		};
		tokio::time::timeout(super::Duration::from_secs(2), initial)
			.await
			.unwrap();

		for scheduled in [super::NightlightPreset::Night, super::NightlightPreset::Day] {
			super::apply_configured_preset(&service, &config, scheduled)
				.await
				.unwrap();
			assert_eq!(service.state().await.preset, scheduled);

			let updates = async {
				let enabled = enabled.next().await.unwrap().get().await.unwrap();
				let preset = preset.next().await.unwrap().get().await.unwrap();
				let temperature = temperature.next().await.unwrap().get().await.unwrap();
				let brightness = brightness.next().await.unwrap().get().await.unwrap();
				let state = state.next().await.unwrap().get().await.unwrap();
				(enabled, preset, temperature, brightness, state)
			};
			let (enabled, preset, temperature, brightness, state) =
				tokio::time::timeout(super::Duration::from_secs(2), updates)
					.await
					.expect("scheduled preset changed daemon state but did not notify the bar");

			let expected = super::preset_setting(&config, scheduled);
			assert!(enabled);
			assert_eq!(preset, scheduled.as_str());
			assert_eq!(temperature, expected.temperature);
			assert!((brightness - expected.brightness).abs() < 0.000_001);
			assert_eq!(state, (true, true, brightness, temperature, preset));
		}

		service.shutdown().await;
		controller.await.unwrap();
	}

	#[tokio::test]
	async fn controller_loss_reaches_service_supervisor() {
		let (server, _client) = test_connections().await;
		let (command_tx, command_rx) = tokio::sync::mpsc::channel(8);
		let service = super::NightlightDbus {
			inner: std::sync::Arc::new(super::NightlightDbusInner {
				emitter: test_emitter(&server),
				available: true,
				config: config::Nightlight::default(),
				controller: Some(super::NightlightController { command_tx }),
				state: Default::default(),
				suspension: Default::default(),
			}),
		};
		// A failed or panicking real controller drops its command receiver.
		drop(command_rx);
		let result = tokio::time::timeout(
			std::time::Duration::from_millis(50),
			super::wait_for_runtime_exit(&service, &mut None, std::future::pending()),
		)
		.await;
		assert!(
			matches!(result, Ok(Err(_))),
			"controller loss must end the service so its supervisor can restart it"
		);
	}

	#[tokio::test]
	async fn disabled_service_does_not_report_controller_loss()
	-> Result<(), Box<dyn std::error::Error>> {
		let (server, _client) = test_connections().await;
		let service =
			super::NightlightDbus::new(config::Nightlight::default(), test_emitter(&server))
				.await?;
		let result = tokio::time::timeout(
			std::time::Duration::from_millis(50),
			super::wait_for_runtime_exit(&service, &mut None, std::future::pending()),
		)
		.await;
		assert!(result.is_err(), "a disabled service has no worker to lose");
		let result = super::wait_for_runtime_exit(&service, &mut None, async { Ok(()) }).await;
		assert!(result.is_ok(), "normal shutdown must still complete");
		Ok(())
	}

	#[tokio::test]
	async fn completed_reconciler_is_not_awaited_twice() -> Result<(), Box<dyn std::error::Error>> {
		let (server, _client) = test_connections().await;
		let service =
			super::NightlightDbus::new(config::Nightlight::default(), test_emitter(&server))
				.await?;
		let mut reconciler = Some(tokio::spawn(async {}));
		assert!(
			super::wait_for_runtime_exit(&service, &mut reconciler, std::future::pending())
				.await
				.is_err()
		);
		assert!(
			reconciler.is_none(),
			"a completed JoinHandle must be removed before the service cleanup path"
		);
		Ok(())
	}

	#[test]
	fn gamma_control_lock_allows_takeover_after_release() -> Result<(), Box<dyn std::error::Error>>
	{
		let path = std::env::temp_dir().join(format!(
			"subniri-nightlight-test-{}.lock",
			uuid::Uuid::new_v4()
		));
		let first = GammaControlLock::try_acquire(&path)?
			.ok_or_else(|| std::io::Error::other("first gamma control lock acquisition failed"))?;

		assert!(GammaControlLock::try_acquire(&path)?.is_none());

		drop(first);
		let second = GammaControlLock::try_acquire(&path)?
			.ok_or_else(|| std::io::Error::other("gamma control lock was not released on drop"))?;
		drop(second);
		std::fs::remove_file(path)?;

		Ok(())
	}
}
