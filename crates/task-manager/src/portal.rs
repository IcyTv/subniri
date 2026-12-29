//! Opening files with the user's default application, through the XDG
//! desktop portal, as `xdg-open` would, but without running anything.
use std::{collections::HashMap, fs::File, os::fd::AsFd, path::Path};

use zbus::zvariant::{Fd, OwnedObjectPath, Value};

#[zbus::proxy(
	interface = "org.freedesktop.portal.OpenURI",
	default_service = "org.freedesktop.portal.Desktop",
	default_path = "/org/freedesktop/portal/desktop",
	gen_blocking = false
)]
trait OpenUri {
	/// Returns the request, whose `Response` says whether it was opened.
	fn open_file(
		&self, parent_window: &str, fd: Fd<'_>, options: HashMap<&str, Value<'_>>,
	) -> zbus::Result<OwnedObjectPath>;
}

/// Opens `path`, a file or a directory, in the application the user has set
/// for its type: an editor for a unit file, a file manager for a directory.
pub async fn open_file(path: &Path) -> zbus::Result<()> {
	// The portal is handed the file itself, so it needs to be readable by us.
	let file = File::open(path).map_err(|e| zbus::Error::Failure(format!("{e}")))?;
	let connection = zbus::Connection::session().await?;
	OpenUriProxy::new(&connection)
		.await?
		.open_file("", Fd::from(file.as_fd()), HashMap::new())
		.await?;
	Ok(())
}
