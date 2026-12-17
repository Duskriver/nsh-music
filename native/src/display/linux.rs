//! A private session bus connection also bounds the inhibitor's lifetime
//! if the service disappears before we can return its cookie.

use std::time::Duration;
use zbus::blocking::{Connection, connection::Builder};

const SERVICE: &str = "org.freedesktop.ScreenSaver";
const PATH: &str = "/org/freedesktop/ScreenSaver";

pub(super) struct Guard {
    bus: Connection,
    cookie: u32,
}

pub(super) fn acquire() -> Result<Guard, String> {
    let bus = Builder::session()
        .and_then(|builder| builder.method_timeout(Duration::from_secs(5)).build())
        .map_err(|error| error.to_string())?;
    let cookie = bus
        .call_method(
            Some(SERVICE),
            PATH,
            Some(SERVICE),
            "Inhibit",
            &("nsh-music", super::REASON),
        )
        .and_then(|reply| reply.body().deserialize::<u32>())
        .map_err(|error| error.to_string())?;
    Ok(Guard { bus, cookie })
}

impl Drop for Guard {
    fn drop(&mut self) {
        if let Err(error) = self.bus.call_method(
            Some(SERVICE),
            PATH,
            Some(SERVICE),
            "UnInhibit",
            &(self.cookie,),
        ) {
            log::warn!("Release lyrics display inhibitor: {error}");
        }
    }
}
