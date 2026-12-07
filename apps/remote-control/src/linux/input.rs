//! Translate protocol Set-1 keys into Linux evdev keys, then XTest keycodes.
use super::proto::Msg;
use anyhow::{Context, Result, bail, ensure};
use std::collections::BTreeSet;
use x11rb::{
    connection::Connection,
    protocol::{
        xproto::{
            BUTTON_PRESS_EVENT, BUTTON_RELEASE_EVENT, ConnectionExt, KEY_PRESS_EVENT,
            KEY_RELEASE_EVENT, MOTION_NOTIFY_EVENT,
        },
        xtest::ConnectionExt as _,
    },
    rust_connection::RustConnection,
};

pub fn evdev(scan: u16) -> Option<u16> {
    match scan {
        1..=0x53 | 0x56..=0x58 => Some(scan),
        0xe01c => Some(96),
        0xe01d => Some(97),
        0xe035 => Some(98),
        0xe037 => Some(99),
        0xe038 => Some(100),
        0xe047 => Some(102),
        0xe048 => Some(103),
        0xe049 => Some(104),
        0xe04b => Some(105),
        0xe04d => Some(106),
        0xe04f => Some(107),
        0xe050 => Some(108),
        0xe051 => Some(109),
        0xe052 => Some(110),
        0xe053 => Some(111),
        0xe046 => Some(119),
        0xe05b => Some(125),
        0xe05c => Some(126),
        0xe05d => Some(127),
        _ => None,
    }
}
pub fn coordinate(value: u16, size: u16) -> i16 {
    ((u64::from(value) * u64::from(size.saturating_sub(1)) + 32767) / 65535).min(i16::MAX as u64)
        as i16
}
pub struct X11Input {
    connection: RustConnection,
    root: u32,
    keys: BTreeSet<u8>,
    buttons: BTreeSet<u8>,
    wheel: [i32; 2],
}
impl X11Input {
    pub fn connect() -> Result<Self> {
        let (connection, screen) = x11rb::connect(None)?;
        connection
            .xtest_get_version(2, 2)?
            .reply()
            .context("XTest extension unavailable")?;
        let root = connection.setup().roots[screen].root;
        Ok(Self {
            connection,
            root,
            keys: BTreeSet::new(),
            buttons: BTreeSet::new(),
            wheel: [0; 2],
        })
    }
    fn event(&self, kind: u8, detail: u8, x: i16, y: i16) -> Result<()> {
        self.connection
            .xtest_fake_input(kind, detail, 0, self.root, x, y, 0)?
            .check()?;
        Ok(())
    }
    pub fn apply(&mut self, message: &Msg) -> Result<()> {
        match *message {
            Msg::MouseMove { x, y } => {
                let g = self.connection.get_geometry(self.root)?.reply()?;
                ensure!(
                    g.width <= 32768 && g.height <= 32768,
                    "XTest screen exceeds coordinate range"
                );
                self.event(
                    MOTION_NOTIFY_EVENT,
                    0,
                    coordinate(x, g.width),
                    coordinate(y, g.height),
                )?;
            }
            Msg::MouseDelta { dx, dy } => self.event(MOTION_NOTIFY_EVENT, 1, dx, dy)?,
            Msg::MouseButton { button, down } => {
                let detail = match button {
                    0 => 1,
                    1 => 3,
                    2 => 2,
                    3 => 8,
                    4 => 9,
                    _ => bail!("unsupported mouse button"),
                };
                self.event(
                    if down {
                        BUTTON_PRESS_EVENT
                    } else {
                        BUTTON_RELEASE_EVENT
                    },
                    detail,
                    0,
                    0,
                )?;
                if down {
                    self.buttons.insert(detail);
                } else {
                    self.buttons.remove(&detail);
                }
            }
            Msg::Key { scan, down } => {
                let key = evdev(scan).context("unsupported Set-1 key")?;
                let key = u8::try_from(key + 8)?;
                self.event(
                    if down {
                        KEY_PRESS_EVENT
                    } else {
                        KEY_RELEASE_EVENT
                    },
                    key,
                    0,
                    0,
                )?;
                if down {
                    self.keys.insert(key);
                } else {
                    self.keys.remove(&key);
                }
            }
            Msg::Wheel { delta, horizontal } => {
                let axis = usize::from(horizontal);
                self.wheel[axis] += i32::from(delta);
                let steps = self.wheel[axis] / 120;
                self.wheel[axis] %= 120;
                let detail = match (horizontal, steps > 0) {
                    (false, true) => 4,
                    (false, false) => 5,
                    (true, true) => 7,
                    (true, false) => 6,
                };
                for _ in 0..steps.unsigned_abs().min(100) {
                    self.event(BUTTON_PRESS_EVENT, detail, 0, 0)?;
                    self.event(BUTTON_RELEASE_EVENT, detail, 0, 0)?;
                }
            }
            Msg::ReleaseAll => self.release_all()?,
            Msg::TextInput { .. } => {
                bail!("direct UTF-8 text input is not supported by the X11 backend yet")
            }
            _ => {}
        }
        self.connection.flush()?;
        Ok(())
    }
    #[allow(dead_code)]
    pub fn position(&self) -> Result<(u16, u16)> {
        let p = self.connection.query_pointer(self.root)?.reply()?;
        let g = self.connection.get_geometry(self.root)?.reply()?;
        let normalize = |value: i16, size: u16| -> u16 {
            (u64::try_from(value)
                .unwrap_or(0)
                .min(u64::from(size.saturating_sub(1)))
                * 65535
                / u64::from(size.saturating_sub(1).max(1))) as u16
        };
        Ok((normalize(p.root_x, g.width), normalize(p.root_y, g.height)))
    }
    pub fn release_all(&mut self) -> Result<()> {
        let keys = std::mem::take(&mut self.keys);
        let buttons = std::mem::take(&mut self.buttons);
        let mut failure = None;
        for (kind, detail) in keys.into_iter().map(|key| (KEY_RELEASE_EVENT, key)).chain(
            buttons
                .into_iter()
                .map(|button| (BUTTON_RELEASE_EVENT, button)),
        ) {
            if let Err(e) = self.event(kind, detail, 0, 0) {
                failure = Some(e);
            }
        }
        self.wheel = [0; 2];
        self.connection.flush()?;
        if let Some(e) = failure {
            return Err(e);
        }
        Ok(())
    }
}
impl Drop for X11Input {
    fn drop(&mut self) {
        let _ = self.release_all();
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn maps_extended_keys_without_truncation() {
        assert_eq!(evdev(0x1e), Some(30));
        assert_eq!(evdev(0xe01d), Some(97));
        assert_eq!(evdev(0xe048), Some(103));
        assert_eq!(evdev(0xe05b), Some(125));
        assert_eq!(evdev(0), None);
        assert_eq!(evdev(0xff1e), None);
    }
    #[test]
    fn normalized_coordinates_reach_edges() {
        assert_eq!(coordinate(0, 1920), 0);
        assert_eq!(coordinate(65535, 1920), 1919);
        assert_eq!(coordinate(32768, 1920), 960);
        assert_eq!(coordinate(0, 0), 0);
    }
}
