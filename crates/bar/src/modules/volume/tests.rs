use super::*;
use std::{
	path::PathBuf,
	process::{Child, Command, Stdio},
};

const REMOTE: &str = "subniri-pipewire-test";
const SINK: &str = "subniri-test-sink";
const OTHER_SINK: &str = "subniri-test-sink-2";
const SOURCE: &str = "subniri-test-source";

// No session manager, hardware discovery, real-time scheduling or D-Bus.
const CONFIG: &str = r#"
context.properties = {
    core.daemon = true
    core.name = subniri-pipewire-test
    support.dbus = false
}
context.spa-libs = {
    audio.convert.* = audioconvert/libspa-audioconvert
    support.* = support/libspa-support
}
context.modules = [
    { name = libpipewire-module-protocol-native }
    { name = libpipewire-module-metadata }
    { name = libpipewire-module-spa-node-factory }
    { name = libpipewire-module-adapter }
    { name = libpipewire-module-access args = { access.socket = { subniri-pipewire-test = "unrestricted" } } }
]
context.objects = [
    { factory = metadata args = { metadata.name = default } }
    { factory = adapter args = {
        factory.name = support.null-audio-sink
        node.name = subniri-test-sink
        node.description = "Subniri isolated test sink"
        media.class = Audio/Sink
        audio.position = [ FL FR ]
    } }
    { factory = adapter args = {
        factory.name = support.null-audio-sink
        node.name = subniri-test-sink-2
        node.description = "Subniri second test sink"
        media.class = Audio/Sink
        audio.position = [ FL FR ]
    } }
    { factory = adapter args = {
        factory.name = support.null-audio-sink
        node.name = subniri-test-source
        node.description = "Subniri isolated test source"
        media.class = Audio/Source
        audio.position = [ FL FR ]
    } }
]
"#;

type Error = Box<dyn std::error::Error>;

#[test]
#[ignore = "requires private PipeWire and a headless graphics renderer"]
fn audio_popup_layout() -> Result<(), Error> {
	run_private("modules::volume::tests::popup_layout_child")
}

#[tokio::test]
#[ignore = "private PipeWire subprocess helper"]
async fn popup_layout_child() -> Result<(), Error> {
	use crate::modules::layout_tests;

	require_child()?;
	let mut volume = Volume::new()?;
	receive_until(&mut volume, |volume| {
		volume.default_metadata.is_some()
			&& [SINK, OTHER_SINK].iter().all(|name| {
				volume
					.devices
					.values()
					.any(|node| node.name.as_deref() == Some(*name))
			})
	})
	.await?;
	let _ = volume.update(Message::PwEvent(PwEvent::DefaultSinkChanged(SINK.into())));
	let mut renderer = layout_tests::renderer().await?;
	for (theme, colors) in [
		("light", neo_widgets::style::LIGHT),
		("dark", neo_widgets::style::DARK),
	] {
		let popup = layout_tests::capture(
			volume.view_popup(colors),
			&mut renderer,
			colors,
			&format!("audio-{theme}"),
		)?;
		assert_eq!(popup.nodes.first().ok_or("missing popup")?.width, 320.0);
		assert!(popup.texts.contains_key("Input"));
		// The private daemon has no source, so only the input is unavailable.
		assert!(popup.texts.contains_key("Unavailable"));
		assert!(popup.texts.contains_key("Active"));
		assert!(
			!popup.texts.contains_key("Subniri second test sink"),
			"the device menu starts collapsed"
		);
		let sliders = popup
			.nodes
			.iter()
			.filter(|bounds| bounds.height == 18.0 && bounds.width > 50.0)
			.collect::<Vec<_>>();
		assert_eq!(
			sliders.len(),
			2,
			"both output and microphone sliders must be present"
		);
		let output_value = format!(
			"{:.0}%",
			volume
				.devices
				.get(&volume.default_sink.ok_or("missing sink")?)
				.ok_or("missing sink device")?
				.volume
				.percentage()
		);
		for (slider, value) in sliders.iter().zip([output_value.as_str(), "—"]) {
			let label = popup.texts.get(value).ok_or("missing volume label")?;
			assert!(
				(slider.center_y() - label.center_y()).abs() < 0.01,
				"slider and value must share a vertical center"
			);
		}
		assert_eq!(sliders[0].width, sliders[1].width);

		let collapsed_height = popup.nodes.first().ok_or("missing popup")?.height;
		let _ = volume.update(Message::ToggleSinkMenu);
		let expanded = layout_tests::capture(
			volume.view_popup(colors),
			&mut renderer,
			colors,
			&format!("audio-menu-{theme}"),
		)?;
		volume.popup_closed();
		let expanded_popup = expanded.nodes.first().ok_or("missing popup")?;
		assert_eq!(
			expanded_popup.width, 320.0,
			"the menu must not widen the popup"
		);
		assert!(
			expanded_popup.height > collapsed_height,
			"the menu grows the popup"
		);
		assert!(expanded.texts.contains_key("Subniri second test sink"));

		let button = layout_tests::capture(
			volume.view(colors).into(),
			&mut renderer,
			colors,
			&format!("bar-audio-{theme}"),
		)?;
		assert_eq!(
			button.nodes.first().ok_or("missing button")?.height,
			MODULE_HEIGHT
		);
		for bounds in button.texts.values() {
			assert!((bounds.center_y() - 23.0).abs() < 0.01);
		}
	}
	Ok(())
}

#[test]
fn volume_properties_round_trip_and_mute_omits_channels()
-> Result<(), pipewire_native_spa::pod::Error> {
	let channels = [0.125, 0.421875];
	let pod = build_route_props_pod(Some(&channels), Some(false))?;
	let decoded = decode_props(&pod)?;
	assert_eq!(decoded.channel_volums.as_deref(), Some(channels.as_slice()));
	assert_eq!(decoded.mute, Some(false));
	let mute = decode_props(&build_route_props_pod(None, Some(true))?)?;
	assert_eq!(mute.mute, Some(true));
	assert!(mute.channel_volums.is_none());
	Ok(())
}

struct PrivatePipeWire {
	directory: PathBuf,
	daemon: Option<Child>,
}

impl Drop for PrivatePipeWire {
	fn drop(&mut self) {
		if let Some(daemon) = &mut self.daemon {
			let _ = daemon.kill();
			let _ = daemon.wait();
		}
		// Only individually remove the known files created in this test's own
		// exclusive directory. Never recursively remove a runtime directory.
		for name in [
			"audit.conf",
			REMOTE,
			"subniri-pipewire-test.lock",
			"subniri-pipewire-test-manager",
			"subniri-pipewire-test-manager.lock",
		] {
			let _ = std::fs::remove_file(self.directory.join(name));
		}
		let _ = std::fs::remove_dir(&self.directory);
	}
}

fn run_private(test: &str) -> Result<(), Error> {
	use std::os::unix::fs::DirBuilderExt;
	let nonce = std::time::SystemTime::now()
		.duration_since(std::time::UNIX_EPOCH)?
		.as_nanos();
	let directory =
		std::env::temp_dir().join(format!("subniri-pipewire-{}-{nonce}", std::process::id()));
	std::fs::DirBuilder::new().mode(0o700).create(&directory)?;
	let mut fixture = PrivatePipeWire {
		directory,
		daemon: None,
	};
	std::fs::write(fixture.directory.join("audit.conf"), CONFIG)?;
	fixture.daemon = Some(
		Command::new("pipewire")
			.args(["-c"])
			.arg(fixture.directory.join("audit.conf"))
			.env("PIPEWIRE_RUNTIME_DIR", &fixture.directory)
			.env("XDG_RUNTIME_DIR", &fixture.directory)
			.stdout(Stdio::null())
			.stderr(Stdio::piped())
			.spawn()?,
	);
	let deadline = Instant::now() + Duration::from_secs(3);
	loop {
		if std::os::unix::net::UnixStream::connect(fixture.directory.join(REMOTE)).is_ok() {
			break;
		}
		if let Some(daemon) = &mut fixture.daemon
			&& let Some(status) = daemon.try_wait()?
		{
			use std::io::Read;
			let mut error = String::new();
			if let Some(mut stderr) = daemon.stderr.take() {
				stderr.read_to_string(&mut error)?;
			}
			return Err(format!("private PipeWire exited {status}: {error}").into());
		}
		if Instant::now() >= deadline {
			return Err("private PipeWire socket did not become ready".into());
		}
		std::thread::sleep(Duration::from_millis(10));
	}
	let output = Command::new(std::env::current_exe()?)
		.args(["--exact", test, "--ignored", "--nocapture"])
		.env("SUBNIRI_PRIVATE_PIPEWIRE_CHILD", "1")
		.env("PIPEWIRE_RUNTIME_DIR", &fixture.directory)
		.env("XDG_RUNTIME_DIR", &fixture.directory)
		.env("PIPEWIRE_REMOTE", REMOTE)
		.output()?;
	assert!(
		output.status.success(),
		"private PipeWire child failed:\n{}\n{}",
		String::from_utf8_lossy(&output.stdout),
		String::from_utf8_lossy(&output.stderr)
	);
	Ok(())
}

fn require_child() -> Result<(), Error> {
	if std::env::var_os("SUBNIRI_PRIVATE_PIPEWIRE_CHILD").is_none()
		|| std::env::var("PIPEWIRE_REMOTE").as_deref() != Ok(REMOTE)
	{
		return Err("run through the private PipeWire parent test".into());
	}
	Ok(())
}

async fn receive_until(volume: &mut Volume, ready: impl Fn(&Volume) -> bool) -> Result<(), Error> {
	tokio::time::timeout(Duration::from_secs(2), async {
		while !ready(volume) {
			let event = volume.event_rx.recv().await?;
			let _ = volume.update(Message::PwEvent(event));
		}
		Ok::<_, Error>(())
	})
	.await?
}

#[test]
#[ignore = "requires pipewire and pw-cli; creates only a private null sink"]
fn virtual_sink_remains_writable_after_external_update() -> Result<(), Error> {
	run_private("modules::volume::tests::virtual_sink_child")
}

#[test]
#[ignore = "requires private PipeWire; measures mute dispatch under proxy contention"]
fn mute_dispatch_does_not_block_ui() -> Result<(), Error> {
	run_private("modules::volume::tests::mute_dispatch_child")
}

#[tokio::test]
#[ignore = "private PipeWire subprocess helper"]
async fn mute_dispatch_child() -> Result<(), Error> {
	require_child()?;
	let mut volume = Volume::new()?;
	receive_until(&mut volume, |volume| {
		volume.devices.values().any(|node| {
			node.name.as_deref() == Some(SINK) && !node.volume.channel_volums.is_empty()
		})
	})
	.await?;
	let _ = volume.update(Message::PwEvent(PwEvent::DefaultSinkChanged(SINK.into())));
	let id = volume.default_sink.ok_or("missing sink")?;

	let started = Instant::now();
	let _ = volume.update(Message::DefaultSinkMuteToggleRequest);
	let idle_dispatch = started.elapsed();
	receive_until(&mut volume, |volume| {
		volume.devices.get(&id).is_some_and(|node| node.volume.mute)
	})
	.await?;
	let idle_readback = started.elapsed();

	// Exercise the real dependency's method lock, not a substitute UI mutex.
	// POD serialization runs under that lock; another caller holds it for 200ms.
	let proxy = volume
		.node_proxies
		.get(&id)
		.ok_or("missing sink proxy")?
		.clone();
	let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel(0);
	let holder = std::thread::spawn(move || {
		proxy.set_param(
			ParamType::Props,
			ObjectType::Props,
			0,
			Box::new(move |builder| {
				let _ = ready_tx.send(());
				std::thread::sleep(Duration::from_millis(200));
				volume_props(builder, None, Some(true))
			}),
		)
	});
	ready_rx.recv_timeout(Duration::from_secs(2))?;

	let started = Instant::now();
	let _ = volume.update(Message::DefaultSinkMuteToggleRequest);
	let contended_dispatch = started.elapsed();
	holder.join().map_err(|_| "proxy holder panicked")??;
	receive_until(&mut volume, |volume| {
		volume
			.devices
			.get(&id)
			.is_some_and(|node| !node.volume.mute)
	})
	.await?;
	eprintln!(
		"mute timings: idle dispatch={idle_dispatch:?}, idle readback={idle_readback:?}, contended dispatch={contended_dispatch:?}"
	);
	if let Ok(path) = std::env::var("SUBNIRI_MUTE_TIMINGS_FILE") {
		std::fs::write(
			path,
			serde_json::to_vec_pretty(&serde_json::json!({
				"idle_dispatch_us": idle_dispatch.as_secs_f64() * 1_000_000.0,
				"idle_readback_us": idle_readback.as_secs_f64() * 1_000_000.0,
				"contended_dispatch_us": contended_dispatch.as_secs_f64() * 1_000_000.0,
				"injected_proxy_contention_ms": 200,
			}))?,
		)?;
	}
	assert!(
		contended_dispatch < Duration::from_millis(40),
		"mute must not wait for PipeWire's proxy lock on the UI thread: {contended_dispatch:?}"
	);

	volume.sink_writer.invalidate();
	let stale_failure = volume.update(Message::PwEvent(PwEvent::SinkWriteFailed {
		generation: 0,
		error: "old connection failed".into(),
		connection_error: true,
	}));
	assert_eq!(stale_failure.units(), 0);
	assert!(
		volume.connection.is_some(),
		"stale write failures must not disconnect the current session"
	);

	let connection = volume.connection.as_ref().ok_or("missing connection")?;
	let session = Arc::downgrade(&connection.session);
	let (started, waiting) = std::sync::mpsc::channel();
	let (release, blocked) = std::sync::mpsc::channel();
	volume.sink_writer.submit(
		writer::Target::Probe(Box::new(move || {
			started.send(()).map_err(std::io::Error::other)?;
			blocked
				.recv_timeout(Duration::from_secs(2))
				.map_err(std::io::Error::other)
		})),
		None,
		None,
		Some(connection.clone()),
	)?;
	waiting.recv_timeout(Duration::from_secs(2))?;
	drop(volume.connection.take());
	assert!(
		session.upgrade().is_some(),
		"in-flight writes must retain their PipeWire context"
	);

	release.send(())?;
	let (finished, done) = std::sync::mpsc::channel();
	volume.sink_writer.submit(
		writer::Target::Probe(Box::new(move || {
			finished.send(()).map_err(std::io::Error::other)
		})),
		None,
		None,
		None,
	)?;
	done.recv_timeout(Duration::from_secs(2))?;
	assert!(
		session.upgrade().is_none(),
		"the final write must release its connection after orderly loop shutdown"
	);
	Ok(())
}

#[tokio::test]
#[ignore = "private PipeWire subprocess helper"]
async fn virtual_sink_child() -> Result<(), Error> {
	require_child()?;
	let mut volume = Volume::new()?;
	receive_until(&mut volume, |volume| {
		volume.devices.values().any(|node| {
			node.name.as_deref() == Some(SINK) && !node.volume.channel_volums.is_empty()
		})
	})
	.await
	.map_err(|error| format!("initial sink volume was not received: {error}"))?;
	let _ = volume.update(Message::PwEvent(PwEvent::DefaultSinkChanged(SINK.into())));
	let id = volume.default_sink.ok_or("missing test sink")?;
	let output = Command::new("pw-cli")
		.args([
			"-r",
			REMOTE,
			"set-param",
			&id.to_string(),
			"Props",
			"{ channelVolumes = [ 0.125 0.125 ] }",
		])
		.output()?;
	assert!(
		output.status.success(),
		"external test write failed: {}",
		String::from_utf8_lossy(&output.stderr)
	);
	receive_until(&mut volume, |volume| {
		volume
			.devices
			.get(&id)
			.is_some_and(|node| (node.volume.normalized() - 0.5).abs() < 0.01)
	})
	.await
	.map_err(|error| format!("external update was not observed: {error}"))?;
	// Incoming updates demonstrably work. Now drive the same write path as
	// the UI and require an observed server-side change, not an optimistic UI update.
	let _ = volume.update(Message::DefaultSinkVolumeSetRequest(0.75));
	receive_until(&mut volume, |volume| {
		volume
			.devices
			.get(&id)
			.is_some_and(|node| (node.volume.normalized() - 0.75).abs() < 0.01)
	})
	.await
	.map_err(|error| {
		format!(
			"UI write did not change the server volume despite working external updates: {error}"
		)
	})?;
	let _ = volume.update(Message::DefaultSinkVolumeChangeRequest(-0.25));
	receive_until(&mut volume, |volume| {
		volume
			.devices
			.get(&id)
			.is_some_and(|node| (node.volume.normalized() - 0.5).abs() < 0.01)
	})
	.await?;
	let channels = volume
		.devices
		.get(&id)
		.ok_or("missing sink")?
		.volume
		.channel_volums
		.clone();
	let _ = volume.update(Message::DefaultSinkMuteRequest(true));
	receive_until(&mut volume, |volume| {
		volume.devices.get(&id).is_some_and(|node| node.volume.mute)
	})
	.await?;
	assert_eq!(
		volume
			.devices
			.get(&id)
			.ok_or("missing sink")?
			.volume
			.channel_volums,
		channels,
		"mute-only commands must not replace channel volumes"
	);
	let _ = volume.update(Message::DefaultSinkMuteToggleRequest);
	receive_until(&mut volume, |volume| {
		volume
			.devices
			.get(&id)
			.is_some_and(|node| !node.volume.mute)
	})
	.await?;
	Ok(())
}

#[test]
#[ignore = "requires pipewire; creates only a private null sink"]
fn default_metadata_before_node_is_reconciled() -> Result<(), Error> {
	run_private("modules::volume::tests::default_before_node_child")
}

#[tokio::test]
#[ignore = "private PipeWire subprocess helper"]
async fn default_before_node_child() -> Result<(), Error> {
	require_child()?;
	let mut volume = Volume::new()?;
	let _ = volume.update(Message::PwEvent(PwEvent::DefaultSinkChanged(SINK.into())));
	receive_until(&mut volume, |volume| {
		volume
			.devices
			.values()
			.any(|node| node.name.as_deref() == Some(SINK))
	})
	.await?;
	assert!(
		volume.default_sink.is_some(),
		"default name must be retained until its node arrives"
	);
	let id = volume.default_sink.ok_or("missing default sink")?;
	let node = volume.devices.get(&id).ok_or("missing node")?.clone();
	let proxy = volume
		.node_proxies
		.get(&id)
		.ok_or("missing node proxy")?
		.clone();
	// Replay removal/reappearance through the reducer; this tests default
	// bookkeeping, not physical route/profile recovery.
	let _ = volume.update(Message::PwEvent(PwEvent::Disconnected(id)));
	assert!(volume.default_sink.is_none());
	let _ = volume.update(Message::PwEvent(PwEvent::UpsertNode { node, proxy }));
	assert_eq!(volume.default_sink, Some(id));
	let _ = volume.update(Message::PwEvent(PwEvent::DefaultSinkChanged(String::new())));
	assert!(volume.default_sink.is_none());
	assert!(volume.default_sink_name.is_none());
	Ok(())
}

#[test]
fn route_follows_the_nodes_profile_device() {
	const OUT: u32 = SPA_DIRECTION_OUTPUT;
	const IN: u32 = SPA_DIRECTION_INPUT;
	// One HDMI card with several active output routes, as reported live.
	let routes = HashMap::from([
		((45, OUT, 0), "HDMI4"),
		((45, OUT, 1), "HDMI3"),
		((45, OUT, 3), "HDMI1"),
	]);

	assert_eq!(select_route(&routes, 45, OUT, Some(0)), Some(&"HDMI4"));
	assert_eq!(select_route(&routes, 45, OUT, Some(3)), Some(&"HDMI1"));
	assert_eq!(
		select_route(&routes, 45, OUT, Some(2)),
		None,
		"inactive route"
	);
	assert_eq!(
		select_route(&routes, 45, OUT, None),
		None,
		"ambiguous without profile device"
	);
	assert_eq!(
		select_route(&routes, 45, IN, Some(0)),
		None,
		"wrong direction"
	);
	assert_eq!(
		select_route(&routes, 46, OUT, Some(0)),
		None,
		"other device"
	);
}

#[test]
fn single_route_per_direction_is_used_without_profile_device() {
	const OUT: u32 = SPA_DIRECTION_OUTPUT;
	const IN: u32 = SPA_DIRECTION_INPUT;
	// A laptop card: speaker output and microphone input on one device.
	let routes = HashMap::from([((46, OUT, 0), "Speaker"), ((46, IN, 2), "Mic1")]);

	assert_eq!(select_route(&routes, 46, OUT, None), Some(&"Speaker"));
	assert_eq!(select_route(&routes, 46, IN, None), Some(&"Mic1"));
	assert_eq!(select_route(&routes, 46, IN, Some(2)), Some(&"Mic1"));
}

#[test]
fn pending_volume_echo_matching_tolerates_float_noise() {
	assert!(channels_match(
		&[0.08828, 0.08828],
		&[0.088_28, 0.088_280_01]
	));
	assert!(!channels_match(&[0.08828, 0.08828], &[0.063997, 0.063997]));
	assert!(!channels_match(&[0.5], &[0.5, 0.5]));
}

#[test]
#[ignore = "requires pipewire and pw-metadata; creates only private null sinks"]
fn selecting_a_sink_configures_the_default() -> Result<(), Error> {
	run_private("modules::volume::tests::select_sink_child")
}

#[tokio::test]
#[ignore = "private PipeWire subprocess helper"]
async fn select_sink_child() -> Result<(), Error> {
	require_child()?;
	let mut volume = Volume::new()?;
	receive_until(&mut volume, |volume| {
		volume.default_metadata.is_some()
			&& [SINK, OTHER_SINK].iter().all(|name| {
				volume
					.devices
					.values()
					.any(|node| node.name.as_deref() == Some(*name))
			})
	})
	.await?;
	let _ = volume.update(Message::PwEvent(PwEvent::DefaultSinkChanged(SINK.into())));
	let options: Vec<_> = volume
		.device_options(DefaultKind::Sink)
		.iter()
		.map(|node| node.label.clone())
		.collect();
	assert_eq!(
		options,
		["Subniri isolated test sink", "Subniri second test sink"]
	);

	let _ = volume.update(Message::ToggleSinkMenu);
	assert!(volume.sink_menu_open);
	let other = volume
		.devices
		.values()
		.find(|node| node.name.as_deref() == Some(OTHER_SINK))
		.ok_or("missing second sink")?
		.id;
	let _ = volume.update(Message::SelectDefaultSink(other));
	assert!(!volume.sink_menu_open, "selecting closes the menu");

	// No session manager runs here, so only the configured key changes.
	let deadline = Instant::now() + Duration::from_secs(2);
	loop {
		let output = Command::new("pw-metadata")
			.args(["-r", REMOTE, "0", "default.configured.audio.sink"])
			.output()?;
		let stdout = String::from_utf8_lossy(&output.stdout);
		if stdout.contains(&format!("{{\"name\":\"{OTHER_SINK}\"}}")) {
			break;
		}
		if Instant::now() >= deadline {
			return Err(format!("configured default sink was not written: {stdout}").into());
		}
		tokio::time::sleep(Duration::from_millis(20)).await;
	}

	// Sources are not sinks: the request must be refused, not written.
	let _ = volume.update(Message::SelectDefaultSource(other));
	let output = Command::new("pw-metadata")
		.args(["-r", REMOTE, "0", "default.configured.audio.source"])
		.output()?;
	assert!(!String::from_utf8_lossy(&output.stdout).contains(OTHER_SINK));

	volume.popup_closed();
	let _ = volume.update(Message::ToggleSourceMenu);
	volume.popup_closed();
	assert!(!volume.sink_menu_open && !volume.source_menu_open);
	Ok(())
}

#[test]
#[ignore = "requires pipewire; creates only a private null source"]
fn source_volume_and_mute_are_writable() -> Result<(), Error> {
	run_private("modules::volume::tests::source_controls_child")
}

#[tokio::test]
#[ignore = "private PipeWire subprocess helper"]
async fn source_controls_child() -> Result<(), Error> {
	require_child()?;
	let mut volume = Volume::new()?;
	receive_until(&mut volume, |volume| {
		[SINK, SOURCE].iter().all(|name| {
			volume.devices.values().any(|node| {
				node.name.as_deref() == Some(*name) && !node.volume.channel_volums.is_empty()
			})
		})
	})
	.await?;
	let _ = volume.update(Message::PwEvent(PwEvent::DefaultSinkChanged(SINK.into())));
	let _ = volume.update(Message::PwEvent(PwEvent::DefaultSourceChanged(
		SOURCE.into(),
	)));
	let source = volume.default_source.ok_or("missing default source")?;
	let sink = volume.default_sink.ok_or("missing default sink")?;
	let sink_before = volume.devices[&sink].volume.normalized();

	// Must be confirmed by the server, not only shown optimistically: wait for
	// the pending write to clear, then compare the reported value.
	let _ = volume.update(Message::DefaultSourceVolumeSetRequest(0.4));
	receive_until(&mut volume, |volume| {
		!volume.pending_volumes.contains_key(&source)
			&& (volume.devices[&source].volume.normalized() - 0.4).abs() < 0.01
	})
	.await
	.map_err(|error| format!("source volume write was not confirmed: {error}"))?;
	assert!(
		(volume.devices[&sink].volume.normalized() - sink_before).abs() < 0.001,
		"a source write must not touch the sink"
	);

	// Interleaved writes keep separate pending state per node.
	let _ = volume.update(Message::DefaultSourceVolumeSetRequest(0.6));
	let _ = volume.update(Message::DefaultSinkVolumeSetRequest(0.3));
	assert!(volume.pending_volumes.contains_key(&source));
	assert!(volume.pending_volumes.contains_key(&sink));
	receive_until(&mut volume, |volume| {
		volume.pending_volumes.is_empty()
			&& (volume.devices[&source].volume.normalized() - 0.6).abs() < 0.01
			&& (volume.devices[&sink].volume.normalized() - 0.3).abs() < 0.01
	})
	.await
	.map_err(|error| format!("interleaved writes were not confirmed: {error}"))?;

	let channels = volume.devices[&source].volume.channel_volums.clone();
	let _ = volume.update(Message::DefaultSourceMuteToggleRequest);
	receive_until(&mut volume, |volume| volume.devices[&source].volume.mute).await?;
	assert!(!volume.devices[&sink].volume.mute, "sink stays unmuted");
	assert_eq!(
		volume.devices[&source].volume.channel_volums, channels,
		"mute-only commands must not replace channel volumes"
	);
	let _ = volume.update(Message::DefaultSourceMuteRequest(false));
	receive_until(&mut volume, |volume| !volume.devices[&source].volume.mute).await?;
	Ok(())
}
