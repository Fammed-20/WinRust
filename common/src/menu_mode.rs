//! Per-handler context menu destinations shared by Settings and Explorer.
use crate::reg;
use windows_sys::Win32::System::Registry::{REG_SZ, REG_DWORD};

const BLOCKED: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Shell Extensions\Blocked";
const MACHINE: &str = r"HKLM\Software\Microsoft\Windows\CurrentVersion\Shell Extensions\Blocked";
const BOTH: &str = r"HKCU\Software\WinRust\MenuBoth";
const QUICK: &str = "WinRust:Quick";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode { Quick, Windows, Both, Off }

impl Mode {
    fn decode(block: Option<&str>, both: bool) -> Self {
        match block {
            Some(QUICK) => Self::Quick,
            Some(_) => Self::Off,
            None if both => Self::Both,
            None => Self::Windows,
        }
    }

    pub fn read(id: &str) -> Self {
        if reg::exists(MACHINE, Some(id)) { return Self::Off; }
        read_at(id, BLOCKED, BOTH)
    }

    pub fn write(self, id: &str) -> Result<(), u32> {
        write_at(self, id, BLOCKED, BOTH)
    }
}

fn read_at(id: &str, blocked: &str, both: &str) -> Mode {
    let block = reg::raw(blocked, Some(id)).map(|(ty, bytes)| reg::text(ty, &bytes).unwrap_or_default());
    Mode::decode(block.as_deref(), reg::get_dword(both, id) == Some(1))
}

fn write_at(mode: Mode, id: &str, blocked: &str, both: &str) -> Result<(), u32> {
    // Update the secondary flag first. A block always wins until removed.
    let was_both = reg::get_dword(both, id) == Some(1);
    let set_both = |on: bool| if on {
        reg::set_value(both, id, REG_DWORD, &1u32.to_le_bytes())
    } else {
        reg::delete_existing_value(both, id).map(|_| ())
    };
    let changed = was_both != (mode == Mode::Both);
    if changed { set_both(!was_both)?; }
    let result = match mode {
        Mode::Windows | Mode::Both => reg::delete_existing_value(blocked, id).map(|_| ()),
        Mode::Off | Mode::Quick => {
            let marker = if mode == Mode::Quick { QUICK } else { "WinRust" };
            let bytes: Vec<u8> = marker.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
            reg::set_value(blocked, id, REG_SZ, &bytes)
        }
    };
    if result.is_err() && changed { let _ = set_both(was_both); }
    result
}

pub fn quick_ids() -> Vec<String> {
    let mut ids = Vec::new();
    for (name, ty, data) in reg::values(BLOCKED) {
        if reg::text(ty, &data).as_deref() == Some(QUICK) && !reg::exists(MACHINE, Some(&name)) {
            ids.push(name);
        }
    }
    for (name, ty, data) in reg::values(BOTH) {
        if ty == REG_DWORD && data == 1u32.to_le_bytes() && !reg::exists(BLOCKED, Some(&name))
            && !reg::exists(MACHINE, Some(&name)) {
            ids.push(name);
        }
    }
    ids
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn blocks_override_both() {
        assert_eq!(Mode::decode(Some("WinRust"), true), Mode::Off);
        assert_eq!(Mode::decode(Some(""), true), Mode::Off);
        assert_eq!(Mode::decode(Some(QUICK), true), Mode::Quick);
        assert_eq!(Mode::decode(None, false), Mode::Windows);
        assert_eq!(Mode::decode(None, true), Mode::Both);
    }

    #[test]
    fn all_transitions_keep_the_other_handler_unchanged() {
        use windows_sys::Win32::System::Registry::{RegDeleteKeyW, HKEY_CURRENT_USER};
        let key = format!(r"Software\WinRust-MenuTest-{}", std::process::id());
        let path = format!(r"HKCU\{key}");
        let blocked = format!(r"{path}\Blocked");
        let both = format!(r"{path}\Both");
        let modes = [Mode::Quick, Mode::Windows, Mode::Both, Mode::Off];
        write_at(Mode::Both, "other", &blocked, &both).unwrap();
        for from in modes {
            for to in modes {
                write_at(from, "item", &blocked, &both).unwrap();
                write_at(to, "item", &blocked, &both).unwrap();
                assert_eq!(read_at("item", &blocked, &both), to);
                assert_eq!(read_at("other", &blocked, &both), Mode::Both);
                assert_eq!(reg::exists(&blocked, Some("item")), matches!(to, Mode::Off | Mode::Quick));
                assert_eq!(reg::exists(&both, Some("item")), to == Mode::Both);
            }
        }
        for sub in [format!(r"{key}\Both"), format!(r"{key}\Blocked"), key] {
            let wide: Vec<u16> = sub.encode_utf16().chain([0]).collect();
            assert_eq!(unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, wide.as_ptr()) }, 0);
        }
    }
}
