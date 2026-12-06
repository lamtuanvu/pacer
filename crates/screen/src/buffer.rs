//! A screen buffer with scrollback and reflow, ported from xterm.js 6.0.0 `Buffer`, `CircularList`
//! and `BufferReflow` (MIT).
use crate::cell::{Attr, Cell, Line};
use std::collections::{BTreeSet, VecDeque};

pub const TAB_STOP_WIDTH: usize = 8;

#[derive(Clone, Debug)]
pub struct Buffer {
    pub lines: VecDeque<Line>,
    pub max_len: usize,
    pub ydisp: usize,
    pub ybase: usize,
    pub y: usize,
    pub x: usize,
    pub scroll_top: usize,
    pub scroll_bottom: usize,
    pub tabs: BTreeSet<usize>,
    pub saved_x: usize,
    pub saved_y: usize,
    pub saved_fg: u32,
    pub saved_bg: u32,
    pub saved_charset: Option<crate::term::Charset>,
    pub has_scrollback: bool,
    pub cols: usize,
    pub rows: usize,
    scrollback: usize,
}

impl Buffer {
    pub fn new(has_scrollback: bool, cols: usize, rows: usize, scrollback: usize) -> Self {
        let mut buffer = Self {
            lines: VecDeque::new(),
            max_len: if has_scrollback {
                rows.saturating_add(scrollback)
            } else {
                rows
            },
            ydisp: 0,
            ybase: 0,
            y: 0,
            x: 0,
            scroll_top: 0,
            scroll_bottom: rows.saturating_sub(1),
            tabs: BTreeSet::new(),
            saved_x: 0,
            saved_y: 0,
            saved_fg: 0,
            saved_bg: 0,
            saved_charset: None,
            has_scrollback,
            cols,
            rows,
            scrollback,
        };
        buffer.setup_tab_stops(None);
        buffer
    }

    fn correct_len(&self, rows: usize) -> usize {
        if self.has_scrollback {
            rows + self.scrollback
        } else {
            rows
        }
    }

    pub fn blank_line(&self, attr: Attr, wrapped: bool) -> Line {
        Line::new(self.cols, &Cell::null(attr), wrapped)
    }

    pub fn fill_viewport_rows(&mut self, attr: Attr) {
        if self.lines.is_empty() {
            for _ in 0..self.rows {
                let line = self.blank_line(attr, false);
                self.lines.push_back(line);
            }
        }
    }

    /// xterm `CircularList.push`: a full list drops its oldest line.
    pub fn push_line(&mut self, line: Line) {
        self.lines.push_back(line);
        if self.lines.len() > self.max_len {
            self.lines.pop_front();
        }
    }

    pub fn is_full(&self) -> bool {
        self.lines.len() == self.max_len
    }

    /// xterm `CircularList.splice`: remove `delete` lines at `start`, then insert, then trim the front.
    pub fn splice(&mut self, start: usize, delete: usize, items: Vec<Line>) {
        for _ in 0..delete {
            if start < self.lines.len() {
                self.lines.remove(start);
            }
        }
        for (offset, item) in items.into_iter().enumerate() {
            let at = (start + offset).min(self.lines.len());
            self.lines.insert(at, item);
        }
        while self.lines.len() > self.max_len {
            self.lines.pop_front();
        }
    }

    /// xterm `CircularList.shiftElements`.
    pub fn shift_elements(&mut self, start: usize, count: usize, offset: isize) {
        if count == 0 || start >= self.lines.len() {
            return;
        }
        let target = |index: usize| (index as isize + offset).max(0) as usize;
        if offset > 0 {
            for i in (0..count).rev() {
                let Some(line) = self.lines.get(start + i).cloned() else {
                    continue;
                };
                let to = target(start + i);
                if to < self.lines.len() {
                    self.lines[to] = line;
                } else if to == self.lines.len() {
                    self.lines.push_back(line);
                }
            }
            while self.lines.len() > self.max_len {
                self.lines.pop_front();
            }
        } else {
            for i in 0..count {
                let Some(line) = self.lines.get(start + i).cloned() else {
                    continue;
                };
                if let Some(slot) = self.lines.get_mut(target(start + i)) {
                    *slot = line;
                }
            }
        }
    }

    pub fn clear(&mut self) {
        self.ydisp = 0;
        self.ybase = 0;
        self.y = 0;
        self.x = 0;
        self.lines.clear();
        self.scroll_top = 0;
        self.scroll_bottom = self.rows.saturating_sub(1);
        self.setup_tab_stops(None);
    }

    pub fn setup_tab_stops(&mut self, from: Option<usize>) {
        let mut i = match from {
            Some(i) => {
                if self.tabs.contains(&i) {
                    i
                } else {
                    self.prev_stop(Some(i))
                }
            }
            None => {
                self.tabs.clear();
                0
            }
        };
        while i < self.cols {
            self.tabs.insert(i);
            i += TAB_STOP_WIDTH;
        }
    }

    pub fn prev_stop(&self, x: Option<usize>) -> usize {
        let mut x = x.unwrap_or(self.x) as isize;
        loop {
            x -= 1;
            let stop = x >= 0 && self.tabs.contains(&(x as usize));
            if stop || x <= 0 {
                break;
            }
        }
        if x >= self.cols as isize {
            self.cols - 1
        } else {
            x.max(0) as usize
        }
    }

    pub fn next_stop(&self, x: Option<usize>) -> usize {
        let mut x = x.unwrap_or(self.x);
        loop {
            x += 1;
            if self.tabs.contains(&x) || x >= self.cols {
                break;
            }
        }
        if x >= self.cols { self.cols - 1 } else { x }
    }

    pub fn resize(&mut self, new_cols: usize, new_rows: usize) {
        let (new_cols, new_rows) = (new_cols.max(1), new_rows.max(1));
        let null = Cell::null(Attr::default());
        let new_max = self.correct_len(new_rows);
        if new_max > self.max_len {
            self.max_len = new_max;
        }
        if !self.lines.is_empty() {
            if self.cols < new_cols {
                for line in &mut self.lines {
                    line.resize(new_cols, &null);
                }
            }
            let mut add_to_y = 0;
            if self.rows < new_rows {
                for _ in self.rows..new_rows {
                    if self.lines.len() < new_rows + self.ybase {
                        if self.ybase > 0 && self.lines.len() <= self.ybase + self.y + add_to_y + 1
                        {
                            self.ybase -= 1;
                            add_to_y += 1;
                            if self.ydisp > 0 {
                                self.ydisp -= 1;
                            }
                        } else {
                            self.push_line(Line::new(new_cols, &null, false));
                        }
                    }
                }
            } else {
                for _ in new_rows..self.rows {
                    if self.lines.len() > new_rows + self.ybase {
                        if self.lines.len() > self.ybase + self.y + 1 {
                            self.lines.pop_back();
                        } else {
                            self.ybase += 1;
                            self.ydisp += 1;
                        }
                    }
                }
            }
            if new_max < self.max_len {
                let amount = self.lines.len().saturating_sub(new_max);
                if amount > 0 {
                    for _ in 0..amount {
                        self.lines.pop_front();
                    }
                    self.ybase = self.ybase.saturating_sub(amount);
                    self.ydisp = self.ydisp.saturating_sub(amount);
                    self.saved_y = self.saved_y.saturating_sub(amount);
                }
                self.max_len = new_max;
            }
            self.x = self.x.min(new_cols - 1);
            self.y = self.y.min(new_rows - 1);
            self.y += add_to_y;
            self.saved_x = self.saved_x.min(new_cols - 1);
            self.scroll_top = 0;
        }
        self.scroll_bottom = new_rows - 1;
        if self.has_scrollback {
            self.reflow(new_cols, new_rows);
            if self.cols > new_cols {
                for line in &mut self.lines {
                    line.resize(new_cols, &null);
                }
            }
        }
        self.cols = new_cols;
        self.rows = new_rows;
    }

    fn reflow(&mut self, new_cols: usize, new_rows: usize) {
        if self.cols == new_cols {
            return;
        }
        if new_cols > self.cols {
            self.reflow_larger(new_cols, new_rows);
        } else {
            self.reflow_smaller(new_cols, new_rows);
        }
    }

    fn reflow_larger(&mut self, new_cols: usize, new_rows: usize) {
        let null = Cell::null(Attr::default());
        let mut lines: Vec<Line> = self.lines.drain(..).collect();
        let to_remove =
            lines_to_remove(&mut lines, self.cols, new_cols, self.ybase + self.y, &null);
        let mut count_removed = 0;
        if !to_remove.is_empty() {
            let mut layout = Vec::new();
            let mut next = 0;
            let mut index = 0;
            while index < lines.len() {
                if next < to_remove.len() && to_remove[next] == index {
                    let count = to_remove[next + 1];
                    index += count;
                    count_removed += count;
                    next += 2;
                } else {
                    layout.push(index);
                    index += 1;
                }
            }
            self.lines = layout
                .into_iter()
                .map(|index| lines[index].clone())
                .collect();
            self.reflow_larger_adjust_viewport(new_cols, new_rows, count_removed);
        } else {
            self.lines = lines.into();
        }
    }

    fn reflow_larger_adjust_viewport(
        &mut self,
        new_cols: usize,
        new_rows: usize,
        count_removed: usize,
    ) {
        let null = Cell::null(Attr::default());
        for _ in 0..count_removed {
            if self.ybase == 0 {
                if self.y > 0 {
                    self.y -= 1;
                }
                if self.lines.len() < new_rows {
                    self.lines.push_back(Line::new(new_cols, &null, false));
                }
            } else {
                if self.ydisp == self.ybase {
                    self.ydisp = self.ydisp.saturating_sub(1);
                }
                self.ybase = self.ybase.saturating_sub(1);
            }
        }
        self.saved_y = self.saved_y.saturating_sub(count_removed);
    }

    fn reflow_smaller(&mut self, new_cols: usize, new_rows: usize) {
        let null = Cell::null(Attr::default());
        let old_cols = self.cols;
        let mut lines: Vec<Line> = self.lines.drain(..).collect();
        let mut to_insert: Vec<(usize, Vec<Line>)> = Vec::new();
        let mut count_to_insert = 0usize;
        let mut y = lines.len() as isize - 1;
        while y >= 0 {
            let mut group_start = y as usize;
            let group_end = group_start;
            if !lines[group_start].wrapped && lines[group_start].trimmed_length() <= new_cols {
                y -= 1;
                continue;
            }
            while lines[group_start].wrapped && group_start > 0 {
                group_start -= 1;
            }
            y = group_start as isize;
            let absolute_y = self.ybase + self.y;
            let original_len = group_end - group_start + 1;
            if absolute_y >= group_start && absolute_y < group_start + original_len {
                y -= 1;
                continue;
            }
            let mut wrapped: Vec<Line> = lines[group_start..=group_end].to_vec();
            let last_line_length = wrapped[wrapped.len() - 1].trimmed_length();
            let dest_lengths = smaller_line_lengths(&wrapped, old_cols, new_cols);
            let lines_to_add = dest_lengths.len() as isize - wrapped.len() as isize;
            let max_len = self.max_len as isize;
            let trimmed_lines = if self.ybase == 0 && self.y != lines.len() - 1 {
                (self.y as isize - max_len + lines_to_add).max(0)
            } else {
                (lines.len() as isize - max_len + lines_to_add).max(0)
            };
            let added = lines_to_add.max(0) as usize;
            for _ in 0..added {
                wrapped.push(Line::new(new_cols, &null, true));
            }
            let mut dest_index = dest_lengths.len() as isize - 1;
            let mut dest_col = dest_lengths.last().copied().unwrap_or(0);
            if dest_col == 0 {
                dest_index -= 1;
                dest_col = usize::try_from(dest_index)
                    .ok()
                    .and_then(|i| dest_lengths.get(i))
                    .copied()
                    .unwrap_or(0);
            }
            let mut src_index = wrapped.len() as isize - lines_to_add - 1;
            let mut src_col = last_line_length;
            while src_index >= 0 {
                let cells_to_copy = src_col.min(dest_col);
                let Ok(dest_at) = usize::try_from(dest_index) else {
                    break;
                };
                if dest_at >= wrapped.len() {
                    break;
                }
                let Some(source) = wrapped.get(src_index as usize).cloned() else {
                    break;
                };
                wrapped[dest_at].copy_cells_from(
                    &source,
                    src_col - cells_to_copy,
                    dest_col - cells_to_copy,
                    cells_to_copy,
                    true,
                );
                dest_col -= cells_to_copy;
                if dest_col == 0 {
                    dest_index -= 1;
                    dest_col = usize::try_from(dest_index)
                        .ok()
                        .and_then(|i| dest_lengths.get(i))
                        .copied()
                        .unwrap_or(0);
                }
                src_col -= cells_to_copy;
                if src_col == 0 {
                    src_index -= 1;
                    let at = src_index.max(0) as usize;
                    src_col = wrapped_trimmed_length(&wrapped, at, old_cols);
                }
            }
            for (i, line) in wrapped.iter_mut().enumerate() {
                if let Some(&length) = dest_lengths.get(i)
                    && length < new_cols
                {
                    line.set_cell(length, &null);
                }
            }
            let mut viewport_adjustments = lines_to_add - trimmed_lines;
            while viewport_adjustments > 0 {
                viewport_adjustments -= 1;
                if self.ybase == 0 {
                    if self.y < new_rows - 1 {
                        self.y += 1;
                        lines.pop();
                    } else {
                        self.ybase += 1;
                        self.ydisp += 1;
                    }
                } else if (self.ybase + new_rows) < self.max_len.min(lines.len() + count_to_insert)
                {
                    if self.ybase == self.ydisp {
                        self.ydisp += 1;
                    }
                    self.ybase += 1;
                }
            }
            self.saved_y = ((self.saved_y as isize + lines_to_add)
                .min((self.ybase + new_rows) as isize - 1))
            .max(0) as usize;
            let new_lines = wrapped.split_off(original_len);
            for (offset, line) in wrapped.into_iter().enumerate() {
                if let Some(slot) = lines.get_mut(group_start + offset) {
                    *slot = line;
                }
            }
            if !new_lines.is_empty() {
                count_to_insert += new_lines.len();
                to_insert.push((group_end + 1 + count_to_insert - new_lines.len(), new_lines));
            }
            y -= 1;
        }
        if to_insert.is_empty() {
            self.lines = lines.into();
            return;
        }
        let original_len = lines.len();
        let final_len = self.max_len.min(original_len + count_to_insert);
        let mut result: Vec<Option<Line>> = vec![None; final_len];
        let mut original_index = original_len as isize - 1;
        let mut next_index = 0;
        let mut inserted_so_far = 0usize;
        let mut i = (self.max_len as isize - 1).min((original_len + count_to_insert) as isize - 1);
        while i >= 0 {
            let due = to_insert.get(next_index).is_some_and(|(start, _)| {
                *start as isize > original_index + inserted_so_far as isize
            });
            if due {
                let new_lines = std::mem::take(&mut to_insert[next_index].1);
                let count = new_lines.len();
                for line in new_lines.into_iter().rev() {
                    if i >= 0
                        && let Some(slot) = result.get_mut(i as usize)
                    {
                        *slot = Some(line);
                    }
                    i -= 1;
                }
                i += 1;
                inserted_so_far += count;
                next_index += 1;
            } else {
                if original_index >= 0
                    && let Some(slot) = result.get_mut(i as usize)
                {
                    *slot = Some(lines[original_index as usize].clone());
                }
                original_index -= 1;
            }
            i -= 1;
        }
        self.lines = result
            .into_iter()
            .map(|line| line.unwrap_or_else(|| Line::new(new_cols, &null, false)))
            .collect();
    }
}

fn wrapped_trimmed_length(lines: &[Line], i: usize, cols: usize) -> usize {
    let Some(line) = lines.get(i) else { return 0 };
    if i + 1 == lines.len() {
        return line.trimmed_length();
    }
    let ends_in_null = !line.has_content(cols - 1) && line.width(cols - 1) == 1;
    let following_wide = lines[i + 1].width(0) == 2;
    if ends_in_null && following_wide {
        cols - 1
    } else {
        cols
    }
}

fn smaller_line_lengths(wrapped: &[Line], old_cols: usize, new_cols: usize) -> Vec<usize> {
    let mut lengths = Vec::new();
    let cells_needed: usize = (0..wrapped.len())
        .map(|i| wrapped_trimmed_length(wrapped, i, old_cols))
        .sum();
    let (mut src_col, mut src_line, mut available) = (0usize, 0usize, 0usize);
    while available < cells_needed {
        if cells_needed - available < new_cols {
            lengths.push(cells_needed - available);
            break;
        }
        src_col += new_cols;
        let old_trimmed = wrapped_trimmed_length(wrapped, src_line, old_cols);
        if src_col > old_trimmed {
            src_col -= old_trimmed;
            src_line += 1;
        }
        let ends_with_wide = src_col > 0
            && wrapped
                .get(src_line)
                .is_some_and(|line| line.width(src_col - 1) == 2);
        if ends_with_wide {
            src_col -= 1;
        }
        let length = if ends_with_wide {
            new_cols - 1
        } else {
            new_cols
        };
        lengths.push(length);
        available += length;
    }
    lengths
}

/// `[start, count, start, count, ...]` of lines that collapse into the previous line of their group.
fn lines_to_remove(
    lines: &mut [Line],
    old_cols: usize,
    new_cols: usize,
    cursor_y: usize,
    null: &Cell,
) -> Vec<usize> {
    let mut to_remove = Vec::new();
    let mut y = 0;
    while y + 1 < lines.len() {
        if !lines[y + 1].wrapped {
            y += 1;
            continue;
        }
        let mut end = y + 1;
        while end < lines.len() && lines[end].wrapped {
            end += 1;
        }
        let mut group: Vec<Line> = lines[y..end].to_vec();
        if cursor_y >= y && cursor_y < end {
            y += group.len();
            continue;
        }
        let mut dest_index = 0usize;
        let mut dest_col = wrapped_trimmed_length(&group, dest_index, old_cols);
        let mut src_index = 1usize;
        let mut src_col = 0usize;
        while src_index < group.len() {
            let src_trimmed = wrapped_trimmed_length(&group, src_index, old_cols);
            let src_remaining = src_trimmed - src_col;
            let dest_remaining = new_cols - dest_col;
            let cells_to_copy = src_remaining.min(dest_remaining);
            let source = group[src_index].clone();
            group[dest_index].copy_cells_from(&source, src_col, dest_col, cells_to_copy, false);
            dest_col += cells_to_copy;
            if dest_col == new_cols {
                dest_index += 1;
                dest_col = 0;
            }
            src_col += cells_to_copy;
            if src_col == src_trimmed {
                src_index += 1;
                src_col = 0;
            }
            if dest_col == 0 && dest_index != 0 && group[dest_index - 1].width(new_cols - 1) == 2 {
                let previous = group[dest_index - 1].clone();
                group[dest_index].copy_cells_from(&previous, new_cols - 1, dest_col, 1, false);
                dest_col += 1;
                group[dest_index - 1].set_cell(new_cols - 1, null);
            }
        }
        group[dest_index].replace_cells(dest_col, new_cols, null, false);
        let mut count = 0;
        for i in (1..group.len()).rev() {
            if i > dest_index || group[i].trimmed_length() == 0 {
                count += 1;
            } else {
                break;
            }
        }
        if count > 0 {
            to_remove.push(y + group.len() - count);
            to_remove.push(count);
        }
        let len = group.len();
        for (offset, line) in group.into_iter().enumerate() {
            lines[y + offset] = line;
        }
        y += len;
    }
    to_remove
}
