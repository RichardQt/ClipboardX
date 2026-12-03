use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, CursorStyle, HighlightStyle, Hsla, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, StyledText, Window, div, hsla,
};

/// Callback invoked whenever a text selection changes so the owning view repaints.
pub type SelectionChangeCallback = Rc<dyn Fn(&mut Window, &mut App)>;

/// Per-view text selection state shared across selectable text regions inside a preview pane,
/// hover preview card, or pinned desktop sticker.
#[derive(Debug, Clone, Default)]
pub struct TextSelectionState {
    active_region: Option<&'static str>,
    anchor: usize,
    head: usize,
    dragging: bool,
    active_text: String,
}

impl TextSelectionState {
    pub fn clear(&mut self) {
        self.active_region = None;
        self.anchor = 0;
        self.head = 0;
        self.dragging = false;
        self.active_text.clear();
    }

    pub fn is_dragging(&self) -> bool {
        self.dragging
    }

    pub fn is_dragging_region(&self, region_id: &'static str) -> bool {
        self.dragging && self.active_region == Some(region_id)
    }

    pub fn finish_drag(&mut self) -> bool {
        if self.dragging {
            self.dragging = false;
            true
        } else {
            false
        }
    }

    pub fn range_for(&self, region_id: &'static str, text: &str) -> Option<Range<usize>> {
        if self.active_region != Some(region_id) {
            return None;
        }
        let start = snap_to_char_boundary(text, self.anchor.min(self.head));
        let end = snap_to_char_boundary(text, self.anchor.max(self.head));
        (start < end).then_some(start..end)
    }

    /// Returns the currently selected substring (if non-empty) for silent clipboard copy.
    pub fn selected_text(&self) -> Option<String> {
        if self.active_region.is_none() || self.active_text.is_empty() {
            return None;
        }
        let start = snap_to_char_boundary(&self.active_text, self.anchor.min(self.head));
        let end = snap_to_char_boundary(&self.active_text, self.anchor.max(self.head));
        if start < end {
            Some(self.active_text[start..end].to_owned())
        } else {
            None
        }
    }

    fn begin_drag(&mut self, region_id: &'static str, text: &str, byte_idx: usize) {
        let idx = snap_to_char_boundary(text, byte_idx);
        self.active_region = Some(region_id);
        self.anchor = idx;
        self.head = idx;
        self.dragging = true;
        self.active_text.clear();
        self.active_text.push_str(text);
    }

    fn select_word(&mut self, region_id: &'static str, text: &str, byte_idx: usize) {
        let (start, end) = word_bounds_at(text, byte_idx);
        self.active_region = Some(region_id);
        self.anchor = start;
        self.head = end;
        self.dragging = false;
        self.active_text.clear();
        self.active_text.push_str(text);
    }

    fn extend_to(&mut self, region_id: &'static str, text: &str, byte_idx: usize) -> bool {
        let idx = snap_to_char_boundary(text, byte_idx);
        if self.active_region != Some(region_id) {
            self.begin_drag(region_id, text, idx);
            return true;
        }
        if self.head != idx {
            self.head = idx;
            if self.active_text != text {
                self.active_text.clear();
                self.active_text.push_str(text);
            }
            return true;
        }
        false
    }
}

/// Clear browser-like translucent blue selection fill calibrated for both dark and light surfaces.
pub fn selection_highlight_bg(is_dark: bool) -> Hsla {
    if is_dark {
        hsla(213.0 / 360.0, 0.92, 0.56, 0.36)
    } else {
        hsla(213.0 / 360.0, 0.95, 0.55, 0.26)
    }
}

/// Renders a browser-style drag-selectable text block supporting optional syntax highlights,
/// double-click word selection, Shift+click range extension, and crisp blue selection fills.
/// Stops mouse-down/move propagation so dragging text never triggers parent window blind-drag.
pub fn selectable_text_element(
    region_id: &'static str,
    text: String,
    base_highlights: Vec<(Range<usize>, HighlightStyle)>,
    selection: Rc<RefCell<TextSelectionState>>,
    is_dark: bool,
    on_change: SelectionChangeCallback,
) -> AnyElement {
    let sel_range = selection.borrow().range_for(region_id, &text);
    let sel_bg = selection_highlight_bg(is_dark);
    let merged_highlights = merge_selection_highlight(&text, base_highlights, sel_range, sel_bg);

    let styled = if merged_highlights.is_empty() {
        StyledText::new(text.clone())
    } else {
        StyledText::new(text.clone()).with_highlights(merged_highlights)
    };
    let layout = styled.layout().clone();

    let sel_down = Rc::clone(&selection);
    let layout_down = layout.clone();
    let text_down = text.clone();
    let change_down = Rc::clone(&on_change);

    let sel_move = Rc::clone(&selection);
    let layout_move = layout;
    let text_move = text;
    let change_move = Rc::clone(&on_change);

    let sel_up = Rc::clone(&selection);
    let change_up = Rc::clone(&on_change);

    let sel_up_out = selection;
    let change_up_out = on_change;

    div()
        .id(region_id)
        .w_full()
        .cursor(CursorStyle::IBeam)
        .on_mouse_down(MouseButton::Left, move |ev: &MouseDownEvent, window, cx| {
            cx.stop_propagation();
            let raw_idx = match layout_down.index_for_position(ev.position) {
                Ok(i) | Err(i) => i,
            };
            {
                let mut state = sel_down.borrow_mut();
                if ev.click_count >= 2 {
                    state.select_word(region_id, &text_down, raw_idx);
                } else if ev.modifiers.shift && state.active_region == Some(region_id) {
                    state.extend_to(region_id, &text_down, raw_idx);
                    state.dragging = true;
                } else {
                    state.begin_drag(region_id, &text_down, raw_idx);
                }
            }
            change_down(window, cx);
        })
        .on_mouse_move(move |ev: &MouseMoveEvent, window, cx| {
            let active = sel_move.borrow().is_dragging_region(region_id);
            if !active {
                return;
            }
            if ev.pressed_button != Some(MouseButton::Left) {
                if sel_move.borrow_mut().finish_drag() {
                    change_move(window, cx);
                }
                return;
            }
            cx.stop_propagation();
            let raw_idx = match layout_move.index_for_position(ev.position) {
                Ok(i) | Err(i) => i,
            };
            let changed = sel_move
                .borrow_mut()
                .extend_to(region_id, &text_move, raw_idx);
            if changed {
                change_move(window, cx);
            }
        })
        .on_mouse_up(MouseButton::Left, move |_ev: &MouseUpEvent, window, cx| {
            if sel_up.borrow_mut().finish_drag() {
                cx.stop_propagation();
                change_up(window, cx);
            }
        })
        .on_mouse_up_out(MouseButton::Left, move |_ev: &MouseUpEvent, window, cx| {
            if sel_up_out.borrow_mut().finish_drag() {
                change_up_out(window, cx);
            }
        })
        .child(styled)
        .into_any_element()
}

/// Snaps `byte_idx` to the nearest valid UTF-8 char boundary `<= byte_idx.min(text.len())`.
pub fn snap_to_char_boundary(text: &str, byte_idx: usize) -> usize {
    let mut idx = byte_idx.min(text.len());
    while idx > 0 && !text.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

/// Computes double-click word/token bounds around `byte_idx` (UTF-8 safe for ASCII, code, & CJK).
pub fn word_bounds_at(text: &str, byte_idx: usize) -> (usize, usize) {
    if text.is_empty() {
        return (0, 0);
    }
    let idx = snap_to_char_boundary(text, byte_idx);
    let target_start = if idx < text.len() {
        idx
    } else {
        text.char_indices().next_back().map_or(0, |(i, _)| i)
    };
    let Some(ch) = text[target_start..].chars().next() else {
        return (0, 0);
    };
    let class = char_word_class(ch);
    let mut start = target_start;
    for (i, c) in text[..target_start].char_indices().rev() {
        if char_word_class(c) == class {
            start = i;
        } else {
            break;
        }
    }
    let mut end = target_start + ch.len_utf8();
    for (rel, c) in text[end..].char_indices() {
        if char_word_class(c) == class {
            end = target_start + ch.len_utf8() + rel + c.len_utf8();
        } else {
            break;
        }
    }
    (start, end)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WordClass {
    AsciiWord,
    Whitespace,
    Cjk,
    Punct,
}

fn char_word_class(ch: char) -> WordClass {
    if ch.is_whitespace() {
        WordClass::Whitespace
    } else if ch.is_ascii_alphanumeric() || ch == '_' {
        WordClass::AsciiWord
    } else if matches!(
        ch as u32,
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0x3040..=0x30FF | 0xAC00..=0xD7AF
    ) {
        WordClass::Cjk
    } else {
        WordClass::Punct
    }
}

/// Merges a translucent selection background range into sorted non-overlapping base highlights
/// while strictly preserving UTF-8 char boundaries and existing syntax foreground colors.
pub fn merge_selection_highlight(
    text: &str,
    base_highlights: Vec<(Range<usize>, HighlightStyle)>,
    sel_range: Option<Range<usize>>,
    sel_bg: Hsla,
) -> Vec<(Range<usize>, HighlightStyle)> {
    let Some(sel) = sel_range else {
        return base_highlights;
    };
    let sel_start = snap_to_char_boundary(text, sel.start);
    let sel_end = snap_to_char_boundary(text, sel.end);
    if sel_start >= sel_end {
        return base_highlights;
    }

    let sel_only = HighlightStyle {
        background_color: Some(sel_bg),
        ..Default::default()
    };

    if base_highlights.is_empty() {
        return vec![(sel_start..sel_end, sel_only)];
    }

    // Collect every unique sorted boundary point across base spans and selection range.
    let mut cuts = Vec::with_capacity(base_highlights.len() * 2 + 2);
    cuts.push(sel_start);
    cuts.push(sel_end);
    for (r, _) in &base_highlights {
        let s = snap_to_char_boundary(text, r.start);
        let e = snap_to_char_boundary(text, r.end);
        if s < e {
            cuts.push(s);
            cuts.push(e);
        }
    }
    cuts.sort_unstable();
    cuts.dedup();

    let mut out = Vec::with_capacity(cuts.len());
    for pair in cuts.windows(2) {
        let a = pair[0];
        let b = pair[1];
        if a >= b {
            continue;
        }
        let in_sel = a >= sel_start && b <= sel_end;
        let base_style = base_highlights
            .iter()
            .find(|(r, _)| r.start <= a && r.end >= b)
            .map(|(_, st)| *st);
        match (base_style, in_sel) {
            (Some(mut st), true) => {
                st.background_color = Some(sel_bg);
                out.push((a..b, st));
            }
            (Some(st), false) => {
                out.push((a..b, st));
            }
            (None, true) => {
                out.push((a..b, sel_only));
            }
            (None, false) => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snaps_utf8_boundaries_and_selects_words_safely() {
        let sample = "hello 世界_42!";
        assert_eq!(snap_to_char_boundary(sample, 7), 6); // inside '世' (bytes 6..9)
        assert_eq!(word_bounds_at(sample, 2), (0, 5)); // "hello"
        let (s, e) = word_bounds_at(sample, 6);
        assert_eq!(&sample[s..e], "世界");
    }

    #[test]
    fn merges_selection_background_over_syntax_highlights_without_overlap() {
        let code = "let value = 42;";
        let kw_style = HighlightStyle {
            color: Some(hsla(0.75, 0.8, 0.7, 1.0)),
            ..Default::default()
        };
        let num_style = HighlightStyle {
            color: Some(hsla(0.1, 0.8, 0.6, 1.0)),
            ..Default::default()
        };
        let base = vec![(0..3, kw_style), (12..14, num_style)];
        let sel_bg = selection_highlight_bg(true);

        let merged = merge_selection_highlight(code, base, Some(2..13), sel_bg);
        // Expected disjoint ordered segments:
        // 0..2 (kw), 2..3 (kw+sel), 3..12 (sel), 12..13 (num+sel), 13..14 (num)
        assert_eq!(merged.len(), 5);
        assert_eq!(merged[0].0, 0..2);
        assert!(merged[0].1.background_color.is_none());
        assert_eq!(merged[1].0, 2..3);
        assert_eq!(merged[1].1.color, kw_style.color);
        assert_eq!(merged[1].1.background_color, Some(sel_bg));
        assert_eq!(merged[2].0, 3..12);
        assert_eq!(merged[2].1.background_color, Some(sel_bg));
        assert_eq!(merged[3].0, 12..13);
        assert_eq!(merged[3].1.color, num_style.color);
        assert_eq!(merged[3].1.background_color, Some(sel_bg));
        assert_eq!(merged[4].0, 13..14);
        assert!(merged[4].1.background_color.is_none());
    }
}
