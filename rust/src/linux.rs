mod media;
mod sound;
mod streams;

pub use media::Media;
pub use sound::{Sound, follow_audio};

use anyhow::Result;
use std::time::Duration;
use zbus::blocking::{Connection, connection::Builder};

const PREFIX: &str = "org.mpris.MediaPlayer2.";
const TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Default)]
struct Session(Option<Connection>);

impl Session {
    fn with<T>(&mut self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let connection = match self.0.take() {
            Some(connection) => connection,
            None => Builder::session()?.method_timeout(TIMEOUT).build()?,
        };
        let result = f(&connection);
        if result.as_ref().err().is_none_or(remote) {
            self.0 = Some(connection);
        }
        result
    }
}

fn remote(error: &anyhow::Error) -> bool {
    matches!(
        error.downcast_ref(),
        Some(zbus::Error::MethodError(..) | zbus::Error::FDO(_))
    )
}

fn bus_call<T: serde::de::DeserializeOwned + zbus::zvariant::Type>(
    bus: &Connection,
    method: &str,
    body: &(impl serde::Serialize + zbus::zvariant::Type),
) -> Result<T> {
    Ok(bus
        .call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            method,
            body,
        )?
        .body()
        .deserialize()?)
}
