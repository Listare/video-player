//! Minimal niri IPC helper for the examples' small-window mode.
//!
//! Tiling Wayland compositors such as niri ignore client-side resize requests
//! and do not implement always-on-top. When `NIRI_SOCKET` is available we ask
//! niri to move the window to floating and resize it through its IPC socket.

pub fn is_niri() -> bool {
    std::env::var_os("NIRI_SOCKET").is_some_and(|value| !value.is_empty())
}

/// Asks niri to float and position the window without blocking the UI thread.
///
/// The new window is not mapped yet when we create it, so niri's window list
/// may only contain it on a later IPC round trip. Polling on a worker thread
/// keeps that wait (and the compositor round trips) out of input/redraw.
#[cfg(target_os = "linux")]
pub fn compact_async(enter: bool, width: f64, height: f64, title_hint: Option<&str>) {
    let Some(socket) = std::env::var_os("NIRI_SOCKET").filter(|value| !value.is_empty()) else {
        return;
    };
    let title_hint = title_hint.map(str::to_owned);
    let _ = std::thread::Builder::new()
        .name("niri-compact".into())
        .spawn(move || {
            if let Err(error) = linux::place(&socket, enter, width, height, title_hint.as_deref()) {
                eprintln!("niri compact failed: {error:#}");
            }
        });
}

#[cfg(not(target_os = "linux"))]
pub fn compact_async(_enter: bool, _width: f64, _height: f64, _title_hint: Option<&str>) {}

#[cfg(target_os = "linux")]
mod linux {
    use anyhow::{Context, Result, anyhow, bail};
    use std::{
        ffi::OsStr,
        io::{BufRead, BufReader, Write},
        os::unix::net::UnixStream,
        thread,
        time::Duration,
    };

    use serde_json::{Value, json};

    pub fn place(
        socket: &OsStr,
        enter: bool,
        width: f64,
        height: f64,
        title_hint: Option<&str>,
    ) -> Result<()> {
        let id = window_id(socket, title_hint)?;
        let action = |name: &str, fields: Value| -> Result<Value> {
            request(socket, json!({"Action": {name: fields}}))
        };
        if enter {
            action("MoveWindowToFloating", json!({"id": id}))?;
        }
        action(
            "SetWindowWidth",
            json!({"id": id, "change": {"SetFixed": width.round() as i32}}),
        )?;
        action(
            "SetWindowHeight",
            json!({"id": id, "change": {"SetFixed": height.round() as i32}}),
        )?;
        if enter {
            let (actual_width, actual_height) = tile_size(socket, id, width, height)?;
            action(
                "MoveFloatingWindow",
                json!({"id": id, "x": {"SetProportion": 100.0}, "y": {"SetProportion": 100.0}}),
            )?;
            let offset = |size: f64| (size / 4.0).clamp(10.0, 75.0) - size - 20.0;
            action(
                "MoveFloatingWindow",
                json!({
                    "id": id,
                    "x": {"AdjustFixed": offset(actual_width)},
                    "y": {"AdjustFixed": offset(actual_height)}
                }),
            )?;
        } else {
            action("MoveWindowToTiling", json!({"id": id}))?;
            action("ResetWindowHeight", json!({"id": id}))?;
        }
        Ok(())
    }

    fn window_id(socket: &OsStr, title_hint: Option<&str>) -> Result<u64> {
        let pid = u64::from(std::process::id());
        for _ in 0..8 {
            let windows = request(socket, json!("Windows"))?;
            if let Some(window) = windows["Windows"].as_array().and_then(|windows| {
                windows.iter().find(|window| {
                    window["pid"].as_u64() == Some(pid)
                        && title_hint.is_none_or(|hint| {
                            window["title"]
                                .as_str()
                                .is_some_and(|title| title.contains(hint))
                        })
                })
            }) && let Some(id) = window["id"].as_u64()
            {
                return Ok(id);
            }
            thread::sleep(Duration::from_millis(50));
        }
        bail!("niri: could not find the player window")
    }

    fn tile_size(socket: &OsStr, id: u64, width: f64, height: f64) -> Result<(f64, f64)> {
        let mut actual = (width, height);
        for _ in 0..6 {
            let windows = request(socket, json!("Windows"))?;
            let Some(window) = windows["Windows"]
                .as_array()
                .and_then(|windows| windows.iter().find(|window| window["id"] == id))
            else {
                break;
            };
            let tile = &window["layout"]["tile_size"];
            actual = (
                tile[0].as_f64().unwrap_or(width),
                tile[1].as_f64().unwrap_or(height),
            );
            if (actual.0 - width).abs() <= 2.0 && (actual.1 - height).abs() <= 2.0 {
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        Ok(actual)
    }

    fn request(socket: &OsStr, body: Value) -> Result<Value> {
        let mut connection = UnixStream::connect(socket).context("niri: IPC connect failed")?;
        let _ = connection.set_read_timeout(Some(Duration::from_millis(250)));
        let _ = connection.set_write_timeout(Some(Duration::from_millis(250)));
        writeln!(connection, "{body}").context("niri: IPC write failed")?;
        let mut line = String::new();
        BufReader::new(connection)
            .read_line(&mut line)
            .context("niri: IPC read failed")?;
        let mut result: Value =
            serde_json::from_str(&line).context("niri: invalid IPC response")?;
        if result.get("Ok").is_none() {
            return Err(anyhow!(result["Err"].to_string()));
        }
        Ok(result["Ok"].take())
    }
}
