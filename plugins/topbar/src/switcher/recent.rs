//! Remember the last Alt+Tab handoff and the order before Show desktop. A minimized source can sink to the
//! bottom of the Z-order before the next Alt+Tab.
use super::*;

thread_local! {
    static DESKTOP: RefCell<Vec<HWND>> = const { RefCell::new(Vec::new()) };
    static LAST: Cell<Option<(HWND, HWND)>> = const { Cell::new(None) };
}

/// A modal popup can hold focus while only its owner has a card. Prefer an
/// exact card, then the nearest listed owner (the root may be a hidden proxy).
pub(super) fn card_for(mut w: HWND, cards: &[HWND]) -> Option<HWND> {
    for _ in 0..16 {
        if w.is_null() { break; }
        if cards.contains(&w) { return Some(w); }
        w = unsafe { GetWindow(w, GW_OWNER) };
    }
    None
}

pub(super) fn remember(from: HWND, to: HWND) {
    DESKTOP.take();
    let from = SW.with_borrow(|(cards, _)| card_for(from, cards));
    LAST.set(from.filter(|&w| w != to).map(|w| (w, to)));
}

pub(super) unsafe fn live_order(windows: &[HWND], front: HWND) -> Vec<HWND> {
    let wins: Vec<_> = windows.iter().map(|&w| (w, GetWindowLongW(w, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST != 0)).collect();
    order(&wins, front)
}

// Run on the bar thread, before the worker can change the Z-order. A second
// press with everything minimized restores the windows and drops the snapshot.
pub(crate) unsafe fn before_desktop() {
    let windows = alt_tab_windows();
    let fg = GetForegroundWindow();
    let front = card_for(fg, &windows).unwrap_or(fg);
    let cards = if windows.iter().any(|&w| IsIconic(w) == 0) { live_order(&windows, front) } else { Vec::new() };
    DESKTOP.set(cards);
}

// Sort the live, monitor-filtered list only. Esc keeps the snapshot for a retry.
// With the desktop in front there is no active card to skip on the first Tab.
pub(super) fn apply_desktop(cards: &mut [HWND], front: HWND) -> bool {
    if cards.contains(&front) {
        DESKTOP.take();
        return false;
    }
    DESKTOP.with_borrow(|saved| {
        if saved.is_empty() || !cards.iter().any(|w| saved.contains(w)) { return false; }
        cards.sort_by_cached_key(|w| saved.iter().position(|s| s == w).unwrap_or(usize::MAX));
        true
    })
}

pub(super) fn order(wins: &[(HWND, bool)], front: HWND) -> Vec<HWND> {
    let mut cards = alt_order::switcher_order(wins, Some(front));
    alt_order::keep_previous(&mut cards, front, LAST.get());
    cards
}

pub(crate) fn foreground(w: HWND) {
    // our bar takes the foreground for a moment just to dismiss a foreign tray menu (#4209)
    if w == crate::BAR.load(Relaxed) as HWND || crate::second::is_bar(w) { return; }
    if w != SWWND.get() && LAST.get().is_some_and(|(_, to)| card_for(w, &[to]).is_none()) {
        LAST.set(None);
    }
}

// Restoring a saved window by hand also ends Show desktop, even if the user
// minimizes it again before opening Alt+Tab.
pub(crate) fn restored(w: HWND) {
    if DESKTOP.with_borrow(|saved| saved.contains(&w)) { DESKTOP.take(); }
}

pub(crate) fn forget(w: HWND) {
    DESKTOP.with_borrow_mut(|saved| saved.retain(|&card| card != w));
    if LAST.get().is_some_and(|(from, to)| from == w || to == w) {
        LAST.set(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_keeps_filtered_order_until_an_app_is_active() {
        let [a, b, c, new] = [1, 2, 3, 4].map(|i| i as HWND);
        DESKTOP.set(vec![a, b, c]);
        let mut cards = [c, b, a];
        assert!(apply_desktop(&mut cards, null_mut()));
        assert_eq!(cards, [a, b, c]);
        let mut filtered = [new, c, a];
        assert!(apply_desktop(&mut filtered, null_mut()));
        assert_eq!(filtered, [a, c, new]);
        forget(a);
        assert!(apply_desktop(&mut cards, null_mut()));
        assert_eq!(cards, [b, c, a]);
        assert!(!apply_desktop(&mut cards, b));
        assert!(!apply_desktop(&mut cards, null_mut()));
    }

    #[test]
    fn restoring_a_saved_window_ends_the_desktop_order() {
        let [a, b, other] = [1, 2, 3].map(|i| i as HWND);
        DESKTOP.set(vec![a, b]);
        restored(other);
        assert!(apply_desktop(&mut [b, a], null_mut()));
        restored(b);
        assert!(!apply_desktop(&mut [b, a], null_mut()));
    }

    // Hidden native windows model a disabled owner and its modal popup without taking focus.
    fn window(owner: HWND, style: u32) -> HWND {
        let w = unsafe { CreateWindowExA(0, c"STATIC".as_ptr().cast(), null(), WS_POPUP | style,
            0, 0, 100, 100, owner, null_mut(), null_mut(), null()) };
        assert!(!w.is_null());
        w
    }

    fn with_dialog(check: impl FnOnce(HWND, HWND, HWND, HWND)) {
        let owner = window(null_mut(), WS_DISABLED);
        let dialog = window(owner, 0);
        let other = window(null_mut(), 0);
        let third = window(null_mut(), 0);
        SW.set((vec![owner, other, third], 1));
        check(owner, dialog, other, third);
        LAST.set(None);
        SW.take();
        unsafe { DestroyWindow(owner); DestroyWindow(other); DestroyWindow(third); }
    }

    #[test]
    fn nested_dialog_prefers_the_nearest_card_and_respects_filtered_windows() {
        with_dialog(|owner, dialog, other, _| {
            let nested = window(dialog, 0);
            assert_eq!(card_for(nested, &[owner, dialog]), Some(dialog));
            assert_eq!(card_for(nested, &[owner]), Some(owner));
            assert_eq!(card_for(nested, &[other]), None);
            assert_eq!(card_for(dialog, &[owner, dialog]), Some(dialog));
        });
    }

    #[test]
    fn switch_from_owned_dialog_remembers_the_listed_owner() {
        with_dialog(|owner, dialog, other, third| {
            remember(dialog, other);
            foreground(other);
            assert_eq!(order(&[(other, false), (third, false), (owner, true)], other), [other, owner, third]);
        });
    }

    #[test]
    fn switch_to_owned_dialog_keeps_the_previous_app_until_focus_moves_elsewhere() {
        with_dialog(|owner, dialog, other, third| {
            remember(other, owner);
            foreground(dialog);
            let wins = [(owner, false), (third, false), (other, false)];
            let front = card_for(dialog, &[other, third, owner]).unwrap();
            assert_eq!(order(&wins, front), [owner, other, third]);
            foreground(third);
            assert_eq!(order(&wins, owner), [owner, third, other]);
        });
    }
}
