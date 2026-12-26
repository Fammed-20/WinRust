//! Explicitly selected shell extensions in the short menu. The Windows menu
//! also includes handlers assigned to both destinations.
use std::{cell::RefCell, collections::HashSet, path::{Path, PathBuf}};
use windows::{core::*, Win32::{Foundation::*, System::Com::*, UI::{Shell::*, WindowsAndMessaging::*}}};
use windows_sys::Win32::Foundation::POINT as RawPoint;
use winrust_common::reg;
use super::menu_util::{invoke_shell_verb, CMIC_MASK_ASYNCOK};

const FIRST: u32 = 0x4000;
const LAST: u32 = 0x7fff;

fn guid(s: &str) -> Option<GUID> {
    let raw = s.trim().trim_end_matches('-').strip_prefix('{')?.strip_suffix('}')?;
    if !raw.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') { return None; }
    let hex = raw.replace('-', "");
    if hex.len() != 32 { return None; }
    u128::from_str_radix(&hex, 16).ok().map(GUID::from_u128)
}

fn selected() -> Vec<GUID> {
    winrust_common::menu_mode::quick_ids().iter().filter_map(|name| guid(name)).collect()
}

fn registered(roots: &[&str], wanted: &[GUID]) -> Vec<GUID> {
    let mut found = Vec::new();
    for root in roots {
        let base = format!(r"HKCR\{root}\shellex\ContextMenuHandlers");
        for key in reg::subkeys(&base) {
            let id = reg::get_text(&format!(r"{base}\{key}"), "").as_deref().and_then(guid).or_else(|| guid(&key));
            if let Some(id) = id && wanted.contains(&id) && !found.contains(&id) { found.push(id); }
        }
    }
    found
}

struct Handler {
    cm: IContextMenu,
    ids: std::ops::Range<u32>,
    popups: HashSet<usize>,
}
#[derive(Default)]
pub(crate) struct Extensions {
    handlers: Vec<Handler>,
    dir: Option<PathBuf>,
}

thread_local! {
    static ACTIVE: RefCell<Vec<Handler>> = const { RefCell::new(Vec::new()) };
}

pub(super) fn message(msg: u32, wp: usize, lp: isize) -> Option<isize> {
    let id = unsafe {
        match msg {
            WM_DRAWITEM if lp != 0 => (*(lp as *const windows_sys::Win32::UI::Controls::DRAWITEMSTRUCT)).itemID,
            WM_MEASUREITEM if lp != 0 => (*(lp as *const windows_sys::Win32::UI::Controls::MEASUREITEMSTRUCT)).itemID,
            _ => 0,
        }
    };
    let popup = if msg == WM_MENUCHAR { lp as usize } else { wp };
    let cm = ACTIVE.with_borrow(|v| v.iter().find(|h| h.ids.contains(&id) || h.popups.contains(&popup)).map(|h| h.cm.clone()))?;
    unsafe {
        let mut result = LRESULT(0);
        if let Ok(cm) = cm.cast::<IContextMenu3>() {
            cm.HandleMenuMsg2(msg, WPARAM(wp), LPARAM(lp), Some(&mut result)).ok()?;
        } else {
            cm.cast::<IContextMenu2>().ok()?.HandleMenuMsg(msg, WPARAM(wp), LPARAM(lp)).ok()?;
        }
        Some(if id != 0 { 1 } else { result.0 })
    }
}

/// Submenus can be populated lazily. Register their children after the owner's
/// WM_INITMENUPOPUP callback, before Windows asks for measurements.
pub(crate) unsafe fn style_submenu(raw: *mut std::ffi::c_void) {
    if raw.is_null() { return; }
    let owned = ACTIVE.with_borrow_mut(|handlers| {
        let Some(handler) = handlers.iter_mut().find(|h| h.popups.contains(&(raw as usize))) else { return false };
        unsafe {
            let menu = HMENU(raw);
            for pos in 0..GetMenuItemCount(Some(menu)) {
                let child = GetSubMenu(menu, pos);
                if !child.0.is_null() { handler.popups.insert(child.0 as usize); }
            }
        }
        true
    });
    if owned { unsafe { crate::menu::style_rows(raw); } }
}

pub(crate) fn active() -> bool { ACTIVE.with_borrow(|v| !v.is_empty()) }

impl Extensions {
    unsafe fn append(&mut self, menu: HMENU, id: GUID, data: Option<&IDataObject>, folder: Option<*const Common::ITEMIDLIST>) -> Result<()> {
        let first = self.handlers.last().map_or(FIRST, |h| h.ids.end);
        if first > LAST { return Ok(()); }
        unsafe {
            let init: IShellExtInit = CoCreateInstance(&id, None, CLSCTX_INPROC_SERVER)?;
            init.Initialize(folder, data, None)?;
            let cm: IContextMenu = init.cast()?;
            let start = GetMenuItemCount(Some(menu));
            let hr = cm.QueryContextMenu(menu, start as u32, first, LAST, CMF_NORMAL);
            let count = hr.0 as u32 & 0xffff;
            let end = GetMenuItemCount(Some(menu));
            if hr.is_err() || count == 0 || count > LAST + 1 - first {
                for pos in (start..end).rev() { let _ = DeleteMenu(menu, pos as u32, MF_BYPOSITION); }
                return hr.ok();
            }
            let popups = (start..end).map(|i| GetSubMenu(menu, i).0 as usize).filter(|&p| p != 0).collect();
            self.handlers.push(Handler { cm, ids: first..first + count, popups });
            Ok(())
        }
    }

    pub(crate) unsafe fn track(mut self, h: *mut std::ffi::c_void, m: *mut std::ffi::c_void, at: Option<RawPoint>) -> i32 {
        unsafe {
            let mut pt = POINT::default();
            if let Some(p) = at { pt = POINT { x: p.x, y: p.y }; } else { let _ = GetCursorPos(&mut pt); }
            if !self.handlers.is_empty() { crate::menu::style_rows(m); }
            ACTIVE.with_borrow_mut(|v| std::mem::swap(v, &mut self.handlers));
            let id = crate::menu::track_at(h, m, at);
            ACTIVE.with_borrow_mut(|v| std::mem::swap(v, &mut self.handlers));
            let Some(handler) = self.handlers.iter().find(|x| x.ids.contains(&(id as u32))) else { return id };
            let local = id - handler.ids.start as i32 + 1;
            if let Err(e) = invoke_shell_verb(&handler.cm, HWND(h), local, pt, CMIC_MASK_ASYNCOK, self.dir.as_deref()) {
                crate::warn(h, &e.to_string());
            }
            0
        }
    }
}

pub(crate) fn selection(h: *mut std::ffi::c_void, m: *mut std::ffi::c_void, paths: &[PathBuf]) -> Extensions {
    let mut result = Extensions::default();
    let wanted = selected();
    if wanted.is_empty() || paths.is_empty() || paths.iter().any(|p| !p.is_absolute()) { return result; }
    let mut roots = vec!["AllFilesystemObjects"];
    if paths.iter().all(|p| p.is_dir()) {
        roots.push("Folder");
        roots.push(if paths.iter().all(|p| p.parent().is_none()) { "Drive" } else { "Directory" });
    } else if paths.iter().all(|p| p.is_file()) { roots.push("*"); }
    let ids = registered(&roots, &wanted);
    if ids.is_empty() { return result; }
    if let Ok(data) = super::data_object_for(h, paths) {
        for id in ids { unsafe { let _ = result.append(HMENU(m), id, Some(&data), None); } }
    }
    result
}

pub(crate) fn background(m: *mut std::ffi::c_void, dir: &Path) -> Extensions {
    let mut result = Extensions::default();
    let wanted = selected();
    if wanted.is_empty() || !dir.is_dir() { return result; }
    let ids = registered(&[r"Directory\Background"], &wanted);
    if ids.is_empty() { return result; }
    let wide = super::fileop::wide(&dir.to_owned());
    unsafe {
        let mut pidl = std::ptr::null_mut();
        if SHParseDisplayName(PCWSTR(wide.as_ptr()), None, &mut pidl, 0, None).is_ok() {
            result.dir = Some(dir.to_owned());
            for id in ids { let _ = result.append(HMENU(m), id, None, Some(pidl)); }
            CoTaskMemFree(Some(pidl.cast()));
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    const ZIP: &str = "{23170F69-40C1-278A-1000-000100020000}";

    #[test]
    fn registry_id() {
        assert_eq!(guid(ZIP), Some(GUID::from_u128(0x23170f69_40c1_278a_1000_000100020000)));
        assert_eq!(guid("malformed"), None);
    }

    #[test]
    #[ignore = "requires installed 7-Zip shell extension"]
    fn installed_7zip() {
        super::super::init();
        let id = guid(ZIP).unwrap();
        assert_eq!(registered(&["*", "Folder", "Directory"], &[id]), [id]);
        let paths = [std::env::current_exe().unwrap()];
        let data = super::super::data_object_for(std::ptr::null_mut(), &paths).unwrap();
        unsafe {
            let menu = CreatePopupMenu().unwrap();
            let mut ext = Extensions::default();
            ext.append(menu, id, Some(&data), None).unwrap();
            assert!(GetMenuItemCount(Some(menu)) > 0);
            assert!(!ext.handlers[0].ids.is_empty());
            crate::menu::style_rows(menu.0);
            ACTIVE.with_borrow_mut(|v| std::mem::swap(v, &mut ext.handlers));
            let mut menus = vec![menu];
            let mut commands = 0;
            while let Some(popup) = menus.pop() {
                style_submenu(popup.0);
                for i in 0..GetMenuItemCount(Some(popup)) {
                    let child = GetSubMenu(popup, i);
                    if !child.0.is_null() { menus.push(child); }
                    let mut row = MENUITEMINFOW {
                        cbSize: size_of::<MENUITEMINFOW>() as u32,
                        fMask: MIIM_FTYPE | MIIM_DATA | MIIM_ID | MIIM_BITMAP, ..Default::default()
                    };
                    GetMenuItemInfoW(popup, i as u32, true, &mut row).unwrap();
                    assert_ne!(row.fType.0 & MFT_OWNERDRAW.0, 0, "row {i}, id {}, data {}, bitmap {:?}", row.wID, row.dwItemData, row.hbmpItem);
                    if row.fType.0 & MFT_SEPARATOR.0 == 0 { commands += 1; }
                }
            }
            assert!(commands > 1);
            ACTIVE.with_borrow_mut(Vec::clear);
            DestroyMenu(menu).unwrap();
        }
    }
}
