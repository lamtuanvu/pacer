//! Faithful port of xterm.js 6.0.0's reflow-capable `Buffer.resize` and the
//! `BufferReflow` helpers it relies on.
//!
//! xterm applies reflow only to buffers with scrollback (`_isReflowEnabled`).
//! The alternate buffer has no scrollback, so only the plain row/column
//! adjustments (no reflow) apply there. Because the replay gate never scrolls
//! the viewport, `ydisp` is always equal to `ybase` and we need not track it
//! separately.

use super::model::{Buffer, Cell, Line};

fn wrap_trimmed_length(lines: &[Line], i: usize, cols: usize) -> usize {
    if i == lines.len() - 1 {
        return lines[i].get_trimmed_length();
    }
    let ends_in_null = !lines[i].has_content(cols - 1) && lines[i].get_width(cols - 1) == 1;
    let following_starts_wide = lines[i + 1].get_width(0) == 2;
    if ends_in_null && following_starts_wide {
        return cols - 1;
    }
    cols
}

/// `reflowLargerGetLinesToRemove`: gather (index, count) pairs of lines that
/// must be removed because a wrapped run unwraps when the columns grow.
fn get_lines_to_remove(
    lines: &[Line],
    old_cols: usize,
    new_cols: usize,
    buffer_abs_y: i64,
    null_cell: &Cell,
    reflow_cursor_line: bool,
) -> Vec<usize> {
    let mut to_remove: Vec<usize> = Vec::new();
    let len = lines.len();
    if len < 2 {
        return to_remove;
    }
    let mut y = 0usize;
    while y < len - 1 {
        let mut i = y + 1;
        if i >= len || !lines[i].is_wrapped {
            y += 1;
            continue;
        }
        // Gather the wrapped run starting at y.
        let mut wrapped_lines: Vec<Line> = vec![lines[y].clone()];
        while i < len && lines[i].is_wrapped {
            wrapped_lines.push(lines[i].clone());
            i += 1;
        }
        if !reflow_cursor_line {
            if buffer_abs_y >= y as i64 && buffer_abs_y < i as i64 {
                y += wrapped_lines.len() - 1;
                y += 1;
                continue;
            }
        }
        let mut dest_line_index = 0usize;
        let mut dest_col = wrap_trimmed_length(&wrapped_lines, dest_line_index, old_cols);
        let mut src_line_index = 1usize;
        let mut src_col = 0usize;
        while src_line_index < wrapped_lines.len() {
            let src_trimmed = wrap_trimmed_length(&wrapped_lines, src_line_index, old_cols);
            let src_remaining = src_trimmed - src_col;
            let dest_remaining = new_cols - dest_col;
            let cells_to_copy = src_remaining.min(dest_remaining);
            let (src, dst) = (wrapped_lines[src_line_index].clone(), &mut wrapped_lines[dest_line_index]);
            dst.copy_cells_from(&src, src_col, dest_col, cells_to_copy, false);
            dest_col += cells_to_copy;
            if dest_col == new_cols {
                dest_line_index += 1;
                dest_col = 0;
            }
            src_col += cells_to_copy;
            if src_col == src_trimmed {
                src_line_index += 1;
                src_col = 0;
            }
            if dest_col == 0 && dest_line_index != 0 {
                if wrapped_lines[dest_line_index - 1].get_width(new_cols - 1) == 2 {
                    let (last, cur) = (wrapped_lines[dest_line_index - 1].clone(), &mut wrapped_lines[dest_line_index]);
                    cur.copy_cells_from(&last, new_cols - 1, dest_col, 1, false);
                    dest_col += 1;
                    wrapped_lines[dest_line_index - 1].set_cell(new_cols - 1, null_cell);
                }
            }
        }
        wrapped_lines[dest_line_index].replace_cells(dest_col, new_cols, null_cell);
        let mut count_to_remove = 0usize;
        let mut k = wrapped_lines.len();
        while k > 1 {
            k -= 1;
            if k > dest_line_index || wrapped_lines[k].get_trimmed_length() == 0 {
                count_to_remove += 1;
            } else {
                break;
            }
        }
        if count_to_remove > 0 {
            to_remove.push(y + wrapped_lines.len() - count_to_remove);
            to_remove.push(count_to_remove);
        }
        y += wrapped_lines.len() - 1;
        y += 1;
    }
    to_remove
}

/// `reflowLargerCreateNewLayout`.
fn create_new_layout(len: usize, to_remove: &[usize]) -> (Vec<usize>, usize) {
    let mut layout: Vec<usize> = Vec::new();
    let mut next_to_remove_index = 0usize;
    let mut next_to_remove_start = to_remove.get(next_to_remove_index).copied().unwrap_or(usize::MAX);
    let mut count_removed = 0usize;
    let mut i = 0usize;
    while i < len {
        if next_to_remove_start == i {
            let count_to_remove = if to_remove.len() > next_to_remove_index + 1 { to_remove[next_to_remove_index + 1] } else { 0 };
            next_to_remove_index += 2;
            i += count_to_remove;
            count_removed += count_to_remove;
            next_to_remove_start = to_remove.get(next_to_remove_index).copied().unwrap_or(usize::MAX);
        } else {
            layout.push(i);
            i += 1;
        }
    }
    (layout, count_removed)
}

/// `reflowLargerApplyNewLayout`: rearrange the line list to only the kept
/// indexes.
fn apply_new_layout(lines: &mut Vec<Line>, new_layout: &[usize]) {
    let mut new_lines: Vec<Line> = Vec::with_capacity(new_layout.len());
    for &idx in new_layout {
        new_lines.push(lines[idx].clone());
    }
    *lines = new_lines;
}

/// `_reflowLargerAdjustViewport`.
fn adjust_viewport_larger(buf: &mut Buffer, new_cols: usize, new_rows: usize, count_removed: usize) {
    let mut viewport_adjustments = count_removed as i64;
    while viewport_adjustments > 0 {
        viewport_adjustments -= 1;
        if buf.ybase == 0 {
            if buf.y > 0 {
                buf.y -= 1;
            }
            if buf.lines.len() < new_rows {
                buf.lines.push(Line::new(new_cols));
            }
        } else {
            buf.ybase -= 1;
        }
    }
}

/// `reflowSmallerGetNewLineLengths`.
fn get_new_line_lengths(lines: &[Line], old_cols: usize, new_cols: usize) -> Vec<usize> {
    let mut new_line_lengths: Vec<usize> = Vec::new();
    let mut cells_needed = 0usize;
    for i in 0..lines.len() {
        cells_needed += wrap_trimmed_length(lines, i, old_cols);
    }
    let mut src_col = 0usize;
    let mut src_line = 0usize;
    let mut cells_available = 0usize;
    while cells_available < cells_needed {
        if cells_needed - cells_available < new_cols {
            new_line_lengths.push(cells_needed - cells_available);
            break;
        }
        src_col += new_cols;
        let old_trimmed = wrap_trimmed_length(lines, src_line, old_cols);
        if src_col > old_trimmed {
            src_col -= old_trimmed;
            src_line += 1;
        }
        let ends_with_wide = lines[src_line].get_width(src_col - 1) == 2;
        if ends_with_wide {
            src_col -= 1;
        }
        let line_length = if ends_with_wide { new_cols - 1 } else { new_cols };
        new_line_lengths.push(line_length);
        cells_available += line_length;
    }
    new_line_lengths
}

struct Insertion {
    start: usize,
    new_lines: Vec<Line>,
}

/// `_reflowSmaller`. Keeps `buf.lines` as the working list (only shrunken by
/// `pop()` during the pass); insertions are applied in a single reverse pass
/// at the end, mirroring xterm.
fn reflow_smaller(buf: &mut Buffer, new_cols: usize, new_rows: usize) {
    let null_cell = Cell::new();
    let reflow_cursor_line = false;
    let old_cols = buf.cols;
    let mut to_insert: Vec<Insertion> = Vec::new();
    let mut count_to_insert = 0usize;

    let mut y = buf.lines.len() as i64 - 1;
    while y >= 0 {
        let yi = y as usize;
        let is_wrapped = buf.lines[yi].is_wrapped;
        let trimmed = buf.lines[yi].get_trimmed_length();
        if !is_wrapped && trimmed <= new_cols {
            y -= 1;
            continue;
        }
        // Gather the wrapped run ending at y.
        let mut wrapped_lines: Vec<Line> = vec![buf.lines[yi].clone()];
        let mut yy = y;
        while wrapped_lines[0].is_wrapped && yy > 0 {
            let np = yy as usize - 1;
            wrapped_lines.insert(0, buf.lines[np].clone());
            yy -= 1;
        }
        let start_y = yy;
        if !reflow_cursor_line {
            let absolute_y = buf.ybase + buf.y;
            if absolute_y >= start_y && absolute_y < start_y + wrapped_lines.len() as i64 {
                y = start_y;
                y -= 1;
                continue;
            }
        }
        let last_line_length = wrapped_lines[wrapped_lines.len() - 1].get_trimmed_length();
        let dest_line_lengths = get_new_line_lengths(&wrapped_lines, old_cols, new_cols);
        let lines_to_add = dest_line_lengths.len() as i64 - wrapped_lines.len() as i64;
        let trimmed_lines: i64 = if buf.ybase == 0 && buf.y != buf.lines.len() as i64 - 1 {
            (buf.y as i64 - buf.max_len as i64 + lines_to_add).max(0)
        } else {
            (buf.lines.len() as i64 - buf.max_len as i64 + lines_to_add).max(0)
        };

        let mut new_lines: Vec<Line> = Vec::new();
        for _ in 0..lines_to_add {
            let mut nl = Line::new(new_cols);
            nl.is_wrapped = true;
            new_lines.push(nl);
        }
        if !new_lines.is_empty() {
            to_insert.push(Insertion {
                start: start_y as usize + wrapped_lines.len() + count_to_insert,
                new_lines: new_lines.clone(),
            });
            count_to_insert += new_lines.len();
        }
        wrapped_lines.extend(new_lines);

        // Copy buffer data backwards (in-place on the local group).
        let mut dest_line_index = dest_line_lengths.len() as i64 - 1;
        let mut dest_col = *dest_line_lengths.last().unwrap_or(&0) as i64;
        if dest_col == 0 {
            dest_line_index -= 1;
            dest_col = if dest_line_index >= 0 { dest_line_lengths[dest_line_index as usize] as i64 } else { 0 };
        }
        let mut src_line_index = (wrapped_lines.len() as i64) - lines_to_add - 1;
        let mut src_col = last_line_length as i64;
        while src_line_index >= 0 {
            let cells_to_copy = (src_col.min(dest_col)) as usize;
            let di = dest_line_index as usize;
            let si = src_line_index as usize;
            if di >= wrapped_lines.len() {
                break;
            }
            let (src, dst) = (wrapped_lines[si].clone(), &mut wrapped_lines[di]);
            dst.copy_cells_from(&src, src_col as usize - cells_to_copy, dest_col as usize - cells_to_copy, cells_to_copy, true);
            dest_col -= cells_to_copy as i64;
            if dest_col == 0 {
                dest_line_index -= 1;
                if dest_line_index >= 0 {
                    dest_col = dest_line_lengths[dest_line_index as usize] as i64;
                }
            }
            src_col -= cells_to_copy as i64;
            if src_col == 0 {
                src_line_index -= 1;
                let wli = src_line_index.max(0) as usize;
                src_col = wrap_trimmed_length(&wrapped_lines, wli, old_cols) as i64;
            }
        }

        // Null out the end of lines where a wide char wrapped.
        for i in 0..wrapped_lines.len() {
            if dest_line_lengths[i] < new_cols {
                wrapped_lines[i].set_cell(dest_line_lengths[i], &null_cell);
            }
        }

        // Adjust viewport (mirrors xterm; ydisp is always == ybase here).
        let mut viewport_adjustments = lines_to_add - trimmed_lines;
        while viewport_adjustments > 0 {
            viewport_adjustments -= 1;
            if buf.ybase == 0 {
                if buf.y < new_rows as i64 - 1 {
                    buf.y += 1;
                    buf.lines.pop();
                } else {
                    buf.ybase += 1;
                }
            } else {
                let cap = (buf.max_len as i64)
                    .min(buf.lines.len() as i64 + count_to_insert as i64)
                    - new_rows as i64;
                if buf.ybase < cap {
                    buf.ybase += 1;
                }
            }
        }

        y = start_y;
        // Marker adjustments and savedY are not part of GateState; skip.
    }

    // Apply insertions in a single reverse pass.
    if to_insert.is_empty() {
        return;
    }
    let original_lines = std::mem::take(&mut buf.lines);
    let original_len = original_lines.len();
    let new_len = (original_len + count_to_insert).min(buf.max_len);
    let mut out: Vec<Line> = vec![Line::new(new_cols); new_len];
    let mut original_index = original_len as i64 - 1;
    let mut next_insert_index = to_insert.len();
    let mut count_inserted = 0usize;
    let mut i = new_len as i64 - 1;
    while i >= 0 {
        let ii = i as usize;
        if next_insert_index > 0 {
            let ins = &to_insert[next_insert_index - 1];
            if ins.start as i64 > original_index + count_inserted as i64 {
                let nl = &ins.new_lines;
                let mut next_i = nl.len() as i64 - 1;
                while next_i >= 0 {
                    if ii >= new_len {
                        break;
                    }
                    out[ii] = nl[next_i as usize].clone();
                    i -= 1;
                    next_i -= 1;
                }
                i += 1;
                count_inserted += nl.len();
                next_insert_index -= 1;
                continue;
            }
        }
        if original_index >= 0 {
            out[ii] = original_lines[original_index as usize].clone();
            original_index -= 1;
        }
        i -= 1;
    }
    buf.lines = out;
}

/// Full port of xterm `Buffer.resize`. Called by `Buffer::resize`.
pub fn resize(buf: &mut Buffer, new_cols: usize, new_rows: usize) {
    let null_cell = Cell::new();
    let old_cols = buf.cols;
    let old_rows = buf.rows;
    let has_scrollback = !buf.is_alternate && buf.max_len > buf.rows;
    let reflow_enabled = has_scrollback;

    // Grow max length before adjustments to allow room to fill.
    let new_max_len = if has_scrollback { new_rows + super::model::SCROLLBACK } else { new_rows };
    if new_max_len > buf.max_len {
        buf.max_len = new_max_len;
    }

    if !buf.lines.is_empty() {
        // Columns increasing (reducing happens after reflow).
        if old_cols < new_cols {
            for line in buf.lines.iter_mut() {
                line.resize_cells(new_cols, &null_cell);
            }
        }

        // Resize rows in both directions.
        let mut add_to_y = 0i64;
        if old_rows < new_rows {
            for _ in old_rows..new_rows {
                if buf.lines.len() < new_rows + buf.ybase as usize {
                    if buf.ybase > 0 && buf.lines.len() <= buf.ybase as usize + buf.y as usize + add_to_y as usize + 1 {
                        buf.ybase -= 1;
                        add_to_y += 1;
                    } else {
                        buf.lines.push(Line::new(new_cols));
                    }
                }
            }
        } else {
            for _ in new_rows..old_rows {
                if buf.lines.len() > new_rows + buf.ybase as usize {
                    if buf.lines.len() > buf.ybase as usize + buf.y as usize + 1 {
                        buf.lines.pop();
                    } else {
                        buf.ybase += 1;
                    }
                }
            }
        }

        // Reduce max length after adjustments.
        if new_max_len < buf.max_len {
            let amount_to_trim = buf.lines.len().saturating_sub(new_max_len);
            if amount_to_trim > 0 {
                buf.lines.drain(0..amount_to_trim);
                buf.ybase = (buf.ybase - amount_to_trim as i64).max(0);
            }
            buf.max_len = new_max_len;
        }

        // Keep the cursor on screen.
        buf.x = buf.x.min(new_cols.saturating_sub(1));
        buf.y = buf.y.min(new_rows as i64 - 1);
        if add_to_y > 0 {
            buf.y += add_to_y;
        }
        buf.scroll_top = 0;
    }

    buf.scroll_bottom = new_rows.saturating_sub(1);

    if reflow_enabled {
        reflow(buf, new_cols, new_rows);
        // Trim the end of lines if cols shrunk.
        if buf.cols > new_cols {
            for line in buf.lines.iter_mut() {
                line.resize_cells(new_cols, &null_cell);
            }
        }
    }

    buf.cols = new_cols;
    buf.rows = new_rows;

    let _ = (old_cols, old_rows);
}

fn reflow(buf: &mut Buffer, new_cols: usize, new_rows: usize) {
    if buf.cols == new_cols {
        return;
    }
    if new_cols > buf.cols {
        reflow_larger(buf, new_cols, new_rows);
    } else {
        reflow_smaller(buf, new_cols, new_rows);
    }
}

fn reflow_larger(buf: &mut Buffer, new_cols: usize, new_rows: usize) {
    let old_cols = buf.cols;
    let buffer_abs_y = buf.ybase + buf.y;
    let null_cell = Cell::new();
    let mut lines = std::mem::take(&mut buf.lines);
    let to_remove = get_lines_to_remove(&lines, old_cols, new_cols, buffer_abs_y, &null_cell, false);
    if !to_remove.is_empty() {
        let (layout, count_removed) = create_new_layout(lines.len(), &to_remove);
        apply_new_layout(&mut lines, &layout);
        buf.lines = lines;
        adjust_viewport_larger(buf, new_cols, new_rows, count_removed);
    } else {
        buf.lines = lines;
    }
}