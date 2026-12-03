//! UTF-8 decoding and the VT500 escape sequence state machine, matching xterm.js 6.0.0
//! (`Utf8ToUtf32`, `EscapeSequenceParser`, `Params`; MIT).

/// xterm's `Utf8ToUtf32`, quirks included: invalid input is dropped silently, U+FEFF is dropped and a
/// partial sequence is kept between writes in a three byte buffer. Rebuilding a sequence from that buffer
/// stops at a continuation byte whose low six bits are zero (0x80, 0xC0 ...), so a code point that straddles
/// three or more writes can be lost exactly as xterm loses it.
#[derive(Default)]
pub struct Utf8Decoder {
    interim: [u8; 3],
}

impl Utf8Decoder {
    pub fn decode(&mut self, input: &[u8], out: &mut Vec<u32>) {
        let length = input.len();
        if length == 0 {
            return;
        }
        let mut start_pos = 0usize;
        if self.interim[0] != 0 {
            let mut discard = false;
            let first = u32::from(self.interim[0]);
            let mut cp = first
                & if first & 0xE0 == 0xC0 {
                    0x1F
                } else if first & 0xF0 == 0xE0 {
                    0x0F
                } else {
                    0x07
                };
            let mut pos = 0usize;
            loop {
                pos += 1;
                let tmp = if pos < 3 {
                    u32::from(self.interim[pos]) & 0x3F
                } else {
                    0
                };
                if tmp != 0 && pos < 4 {
                    cp = cp.wrapping_shl(6) | tmp;
                } else {
                    break;
                }
            }
            let kind: isize = if first & 0xE0 == 0xC0 {
                2
            } else if first & 0xF0 == 0xE0 {
                3
            } else {
                4
            };
            let missing = kind - pos as isize;
            while (start_pos as isize) < missing {
                if start_pos >= length {
                    return;
                }
                let tmp = input[start_pos];
                start_pos += 1;
                if tmp & 0xC0 != 0x80 {
                    start_pos -= 1;
                    discard = true;
                    break;
                }
                if pos < 3 {
                    self.interim[pos] = tmp;
                }
                pos += 1;
                cp = cp.wrapping_shl(6) | u32::from(tmp & 0x3F);
            }
            if !discard {
                match kind {
                    2 => {
                        if cp < 0x80 {
                            start_pos = start_pos.saturating_sub(1);
                        } else {
                            out.push(cp);
                        }
                    }
                    3 => {
                        if !(cp < 0x0800 || (0xD800..=0xDFFF).contains(&cp) || cp == 0xFEFF) {
                            out.push(cp);
                        }
                    }
                    _ => {
                        if (0x10000..=0x10FFFF).contains(&cp) {
                            out.push(cp);
                        }
                    }
                }
            }
            self.interim = [0; 3];
        }
        let mut i = start_pos;
        while i < length {
            let byte1 = u32::from(input[i]);
            i += 1;
            if byte1 < 0x80 {
                out.push(byte1);
            } else if byte1 & 0xE0 == 0xC0 {
                if i >= length {
                    self.interim[0] = byte1 as u8;
                    return;
                }
                let byte2 = u32::from(input[i]);
                i += 1;
                if byte2 & 0xC0 != 0x80 {
                    i -= 1;
                    continue;
                }
                let code = (byte1 & 0x1F) << 6 | (byte2 & 0x3F);
                if code < 0x80 {
                    i -= 1;
                    continue;
                }
                out.push(code);
            } else if byte1 & 0xF0 == 0xE0 {
                if i >= length {
                    self.interim[0] = byte1 as u8;
                    return;
                }
                let byte2 = u32::from(input[i]);
                i += 1;
                if byte2 & 0xC0 != 0x80 {
                    i -= 1;
                    continue;
                }
                if i >= length {
                    self.interim[0] = byte1 as u8;
                    self.interim[1] = byte2 as u8;
                    return;
                }
                let byte3 = u32::from(input[i]);
                i += 1;
                if byte3 & 0xC0 != 0x80 {
                    i -= 1;
                    continue;
                }
                let code = (byte1 & 0x0F) << 12 | (byte2 & 0x3F) << 6 | (byte3 & 0x3F);
                if code < 0x0800 || (0xD800..=0xDFFF).contains(&code) || code == 0xFEFF {
                    continue;
                }
                out.push(code);
            } else if byte1 & 0xF8 == 0xF0 {
                if i >= length {
                    self.interim[0] = byte1 as u8;
                    return;
                }
                let byte2 = u32::from(input[i]);
                i += 1;
                if byte2 & 0xC0 != 0x80 {
                    i -= 1;
                    continue;
                }
                if i >= length {
                    self.interim[0] = byte1 as u8;
                    self.interim[1] = byte2 as u8;
                    return;
                }
                let byte3 = u32::from(input[i]);
                i += 1;
                if byte3 & 0xC0 != 0x80 {
                    i -= 1;
                    continue;
                }
                if i >= length {
                    self.interim[0] = byte1 as u8;
                    self.interim[1] = byte2 as u8;
                    self.interim[2] = byte3 as u8;
                    return;
                }
                let byte4 = u32::from(input[i]);
                i += 1;
                if byte4 & 0xC0 != 0x80 {
                    i -= 1;
                    continue;
                }
                let code = (byte1 & 0x07) << 18
                    | (byte2 & 0x3F) << 12
                    | (byte3 & 0x3F) << 6
                    | (byte4 & 0x3F);
                if !(0x10000..=0x10FFFF).contains(&code) {
                    continue;
                }
                out.push(code);
            }
        }
    }
}

/// Largest OSC payload kept (xterm.js `PAYLOAD_LIMIT`).
const OSC_PAYLOAD_LIMIT: usize = 10_000_000;
const MAX_VALUE: i64 = 0x7FFF_FFFF;
const MAX_PARAMS: usize = 32;
const MAX_SUB_PARAMS: usize = 32;

/// xterm `Params`: values default to 0, `:` starts sub-parameters, at most 32 of each.
#[derive(Clone, Debug, Default)]
pub struct Params {
    pub values: Vec<i32>,
    pub subs: Vec<Vec<i32>>,
    sub_total: usize,
    reject_digits: bool,
    reject_sub_digits: bool,
    digit_is_sub: bool,
}

impl Params {
    fn reset(&mut self) {
        *self = Self::default();
    }
    fn add_param(&mut self, value: i32) {
        self.digit_is_sub = false;
        if self.values.len() >= MAX_PARAMS {
            self.reject_digits = true;
            return;
        }
        self.values.push(value);
        self.subs.push(Vec::new());
    }
    fn add_sub_param(&mut self, value: i32) {
        self.digit_is_sub = true;
        if self.values.is_empty() {
            return;
        }
        if self.reject_digits || self.sub_total >= MAX_SUB_PARAMS {
            self.reject_sub_digits = true;
            return;
        }
        if let Some(last) = self.subs.last_mut() {
            last.push(value);
            self.sub_total += 1;
        }
    }
    fn add_digit(&mut self, digit: i64) {
        let length = if self.digit_is_sub {
            self.sub_total
        } else {
            self.values.len()
        };
        if self.reject_digits || length == 0 || (self.digit_is_sub && self.reject_sub_digits) {
            return;
        }
        let slot = if self.digit_is_sub {
            self.subs.last_mut().and_then(|subs| subs.last_mut())
        } else {
            self.values.last_mut()
        };
        if let Some(slot) = slot {
            let current = i64::from(*slot);
            *slot = if current != -1 {
                (current * 10 + digit).min(MAX_VALUE)
            } else {
                digit
            } as i32;
        }
    }
    /// `params.params[index]`; xterm's typed array reads 0 past the end.
    pub fn get(&self, index: usize) -> i32 {
        self.values.get(index).copied().unwrap_or(0)
    }
    pub fn len(&self) -> usize {
        self.values.len()
    }
    pub fn sub(&self, index: usize) -> Option<&[i32]> {
        self.subs
            .get(index)
            .filter(|subs| !subs.is_empty())
            .map(Vec::as_slice)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Ground,
    Escape,
    EscapeIntermediate,
    CsiEntry,
    CsiParam,
    CsiIntermediate,
    CsiIgnore,
    SosPmApcString,
    OscString,
    DcsEntry,
    DcsParam,
    DcsIgnore,
    DcsIntermediate,
    DcsPassthrough,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Print,
    Execute,
    Ignore,
    Error,
    CsiDispatch,
    Param,
    Collect,
    EscDispatch,
    Clear,
    DcsHook,
    DcsPut,
    DcsUnhook,
    OscStart,
    OscPut,
    OscEnd,
}

/// What the parser reports; `Screen` implements it.
pub trait Handler {
    /// A run of consecutive printable code points (one `print` call in xterm).
    fn print(&mut self, run: &[u32]);
    fn execute(&mut self, code: u32);
    fn csi(&mut self, params: &Params, collect: u32, final_byte: u32);
    fn esc(&mut self, collect: u32, final_byte: u32);
    /// OSC payload ("10;?"), and whether it ended normally (false when CAN/SUB cancelled it).
    fn osc(&mut self, payload: &str, success: bool);
    /// Non-print actions end a print run and reset the join state.
    fn reset_join_state(&mut self);
}

pub struct Parser {
    state: State,
    params: Params,
    collect: u32,
    osc: String,
    osc_limited: bool,
}

impl Default for Parser {
    fn default() -> Self {
        let mut parser = Self {
            state: State::Ground,
            params: Params::default(),
            collect: 0,
            osc: String::new(),
            osc_limited: false,
        };
        parser.clear();
        parser
    }
}

const NON_ASCII_PRINTABLE: u32 = 0xA0;

const STATES: usize = 14;
type Table = Vec<(Action, State)>;

fn state_index(state: State) -> usize {
    state as usize
}

/// The VT500 transition table of xterm.js, built by the same sequence of `add` calls so that later
/// calls override earlier ones exactly as there.
fn build_table() -> Table {
    use Action as A;
    use State as S;
    let width = NON_ASCII_PRINTABLE as usize + 1;
    let mut table: Table = vec![(A::Error, S::Ground); STATES * width];
    let mut add = |code: u32, state: S, action: A, next: S| {
        table[state_index(state) * width + code as usize] = (action, next)
    };
    let all = [
        S::Ground,
        S::Escape,
        S::EscapeIntermediate,
        S::CsiEntry,
        S::CsiParam,
        S::CsiIntermediate,
        S::CsiIgnore,
        S::SosPmApcString,
        S::OscString,
        S::DcsEntry,
        S::DcsParam,
        S::DcsIgnore,
        S::DcsIntermediate,
        S::DcsPassthrough,
    ];
    let executables: Vec<u32> = (0x00..0x18).chain([0x19]).chain(0x1C..0x20).collect();
    let printables = 0x20..0x7F;
    for code in printables.clone() {
        add(code, S::Ground, A::Print, S::Ground);
    }
    for state in all {
        for code in [0x18, 0x1A, 0x99, 0x9A]
            .into_iter()
            .chain(0x80..0x90)
            .chain(0x90..0x98)
        {
            add(code, state, A::Execute, S::Ground);
        }
        add(0x9C, state, A::Ignore, S::Ground);
        add(0x1B, state, A::Clear, S::Escape);
        add(0x9D, state, A::OscStart, S::OscString);
        for code in [0x98, 0x9E, 0x9F] {
            add(code, state, A::Ignore, S::SosPmApcString);
        }
        add(0x9B, state, A::Clear, S::CsiEntry);
        add(0x90, state, A::Clear, S::DcsEntry);
    }
    for &code in &executables {
        add(code, S::Ground, A::Execute, S::Ground);
        add(code, S::Escape, A::Execute, S::Escape);
    }
    add(0x7F, S::Escape, A::Ignore, S::Escape);
    for &code in &executables {
        add(code, S::OscString, A::Ignore, S::OscString);
        add(code, S::CsiEntry, A::Execute, S::CsiEntry);
    }
    add(0x7F, S::CsiEntry, A::Ignore, S::CsiEntry);
    for &code in &executables {
        add(code, S::CsiParam, A::Execute, S::CsiParam);
    }
    add(0x7F, S::CsiParam, A::Ignore, S::CsiParam);
    for &code in &executables {
        add(code, S::CsiIgnore, A::Execute, S::CsiIgnore);
        add(code, S::CsiIntermediate, A::Execute, S::CsiIntermediate);
    }
    add(0x7F, S::CsiIntermediate, A::Ignore, S::CsiIntermediate);
    for &code in &executables {
        add(
            code,
            S::EscapeIntermediate,
            A::Execute,
            S::EscapeIntermediate,
        );
    }
    add(
        0x7F,
        S::EscapeIntermediate,
        A::Ignore,
        S::EscapeIntermediate,
    );
    add(0x5D, S::Escape, A::OscStart, S::OscString);
    for code in printables.clone() {
        add(code, S::OscString, A::OscPut, S::OscString);
    }
    add(0x7F, S::OscString, A::OscPut, S::OscString);
    for code in [0x9C, 0x1B, 0x18, 0x1A, 0x07] {
        add(code, S::OscString, A::OscEnd, S::Ground);
    }
    for code in 0x1C..0x20 {
        add(code, S::OscString, A::Ignore, S::OscString);
    }
    for code in [0x58, 0x5E, 0x5F] {
        add(code, S::Escape, A::Ignore, S::SosPmApcString);
    }
    for code in printables.clone() {
        add(code, S::SosPmApcString, A::Ignore, S::SosPmApcString);
    }
    for &code in &executables {
        add(code, S::SosPmApcString, A::Ignore, S::SosPmApcString);
    }
    add(0x9C, S::SosPmApcString, A::Ignore, S::Ground);
    add(0x7F, S::SosPmApcString, A::Ignore, S::SosPmApcString);
    add(0x5B, S::Escape, A::Clear, S::CsiEntry);
    for code in 0x40..0x7F {
        add(code, S::CsiEntry, A::CsiDispatch, S::Ground);
    }
    for code in 0x30..0x3C {
        add(code, S::CsiEntry, A::Param, S::CsiParam);
    }
    for code in [0x3C, 0x3D, 0x3E, 0x3F] {
        add(code, S::CsiEntry, A::Collect, S::CsiParam);
    }
    for code in 0x30..0x3C {
        add(code, S::CsiParam, A::Param, S::CsiParam);
    }
    for code in 0x40..0x7F {
        add(code, S::CsiParam, A::CsiDispatch, S::Ground);
    }
    for code in [0x3C, 0x3D, 0x3E, 0x3F] {
        add(code, S::CsiParam, A::Ignore, S::CsiIgnore);
    }
    for code in 0x20..0x40 {
        add(code, S::CsiIgnore, A::Ignore, S::CsiIgnore);
    }
    add(0x7F, S::CsiIgnore, A::Ignore, S::CsiIgnore);
    for code in 0x40..0x7F {
        add(code, S::CsiIgnore, A::Ignore, S::Ground);
    }
    for code in 0x20..0x30 {
        add(code, S::CsiEntry, A::Collect, S::CsiIntermediate);
        add(code, S::CsiIntermediate, A::Collect, S::CsiIntermediate);
    }
    for code in 0x30..0x40 {
        add(code, S::CsiIntermediate, A::Ignore, S::CsiIgnore);
    }
    for code in 0x40..0x7F {
        add(code, S::CsiIntermediate, A::CsiDispatch, S::Ground);
    }
    for code in 0x20..0x30 {
        add(code, S::CsiParam, A::Collect, S::CsiIntermediate);
        add(code, S::Escape, A::Collect, S::EscapeIntermediate);
        add(
            code,
            S::EscapeIntermediate,
            A::Collect,
            S::EscapeIntermediate,
        );
    }
    for code in 0x30..0x7F {
        add(code, S::EscapeIntermediate, A::EscDispatch, S::Ground);
    }
    for code in (0x30..0x50)
        .chain(0x51..0x58)
        .chain([0x59, 0x5A, 0x5C])
        .chain(0x60..0x7F)
    {
        add(code, S::Escape, A::EscDispatch, S::Ground);
    }
    add(0x50, S::Escape, A::Clear, S::DcsEntry);
    for &code in &executables {
        add(code, S::DcsEntry, A::Ignore, S::DcsEntry);
    }
    add(0x7F, S::DcsEntry, A::Ignore, S::DcsEntry);
    for code in 0x1C..0x20 {
        add(code, S::DcsEntry, A::Ignore, S::DcsEntry);
    }
    for code in 0x20..0x30 {
        add(code, S::DcsEntry, A::Collect, S::DcsIntermediate);
    }
    for code in 0x30..0x3C {
        add(code, S::DcsEntry, A::Param, S::DcsParam);
    }
    for code in [0x3C, 0x3D, 0x3E, 0x3F] {
        add(code, S::DcsEntry, A::Collect, S::DcsParam);
    }
    for &code in &executables {
        add(code, S::DcsIgnore, A::Ignore, S::DcsIgnore);
    }
    for code in 0x20..0x80 {
        add(code, S::DcsIgnore, A::Ignore, S::DcsIgnore);
    }
    for code in 0x1C..0x20 {
        add(code, S::DcsIgnore, A::Ignore, S::DcsIgnore);
    }
    for &code in &executables {
        add(code, S::DcsParam, A::Ignore, S::DcsParam);
    }
    add(0x7F, S::DcsParam, A::Ignore, S::DcsParam);
    for code in 0x1C..0x20 {
        add(code, S::DcsParam, A::Ignore, S::DcsParam);
    }
    for code in 0x30..0x3C {
        add(code, S::DcsParam, A::Param, S::DcsParam);
    }
    for code in [0x3C, 0x3D, 0x3E, 0x3F] {
        add(code, S::DcsParam, A::Ignore, S::DcsIgnore);
    }
    for code in 0x20..0x30 {
        add(code, S::DcsParam, A::Collect, S::DcsIntermediate);
    }
    for &code in &executables {
        add(code, S::DcsIntermediate, A::Ignore, S::DcsIntermediate);
    }
    add(0x7F, S::DcsIntermediate, A::Ignore, S::DcsIntermediate);
    for code in 0x1C..0x20 {
        add(code, S::DcsIntermediate, A::Ignore, S::DcsIntermediate);
    }
    for code in 0x20..0x30 {
        add(code, S::DcsIntermediate, A::Collect, S::DcsIntermediate);
    }
    for code in 0x30..0x40 {
        add(code, S::DcsIntermediate, A::Ignore, S::DcsIgnore);
    }
    for code in 0x40..0x7F {
        add(code, S::DcsIntermediate, A::DcsHook, S::DcsPassthrough);
        add(code, S::DcsParam, A::DcsHook, S::DcsPassthrough);
        add(code, S::DcsEntry, A::DcsHook, S::DcsPassthrough);
    }
    for &code in &executables {
        add(code, S::DcsPassthrough, A::DcsPut, S::DcsPassthrough);
    }
    for code in printables {
        add(code, S::DcsPassthrough, A::DcsPut, S::DcsPassthrough);
    }
    add(0x7F, S::DcsPassthrough, A::Ignore, S::DcsPassthrough);
    for code in [0x1B, 0x9C, 0x18, 0x1A] {
        add(code, S::DcsPassthrough, A::DcsUnhook, S::Ground);
    }
    add(NON_ASCII_PRINTABLE, S::Ground, A::Print, S::Ground);
    add(NON_ASCII_PRINTABLE, S::OscString, A::OscPut, S::OscString);
    add(NON_ASCII_PRINTABLE, S::CsiIgnore, A::Ignore, S::CsiIgnore);
    add(NON_ASCII_PRINTABLE, S::DcsIgnore, A::Ignore, S::DcsIgnore);
    add(
        NON_ASCII_PRINTABLE,
        S::DcsPassthrough,
        A::DcsPut,
        S::DcsPassthrough,
    );
    table
}

fn transition(state: State, code: u32) -> (Action, State) {
    static TABLE: std::sync::OnceLock<Table> = std::sync::OnceLock::new();
    let table = TABLE.get_or_init(build_table);
    let code = if code < NON_ASCII_PRINTABLE {
        code
    } else {
        NON_ASCII_PRINTABLE
    };
    table[state_index(state) * (NON_ASCII_PRINTABLE as usize + 1) + code as usize]
}

impl Parser {
    fn clear(&mut self) {
        self.params.reset();
        self.params.add_param(0);
        self.collect = 0;
    }

    pub fn feed<H: Handler>(&mut self, handler: &mut H, data: &[u32]) {
        let length = data.len();
        let mut i = 0;
        while i < length {
            let code = data[i];
            let (action, next) = transition(self.state, code);
            let mut next = next;
            match action {
                Action::Print => {
                    let mut j = i + 1;
                    while j < length {
                        let c = data[j];
                        if c < 0x20 || (c > 0x7E && c < NON_ASCII_PRINTABLE) {
                            break;
                        }
                        j += 1;
                    }
                    handler.print(&data[i..j]);
                    i = j - 1;
                }
                Action::Execute => {
                    handler.execute(code);
                    handler.reset_join_state();
                }
                Action::Ignore | Action::Error => {}
                Action::CsiDispatch => {
                    handler.csi(&self.params, self.collect, code);
                    handler.reset_join_state();
                }
                Action::Param => {
                    loop {
                        match data[i] {
                            0x3B => self.params.add_param(0),
                            0x3A => self.params.add_sub_param(-1),
                            digit => self.params.add_digit(i64::from(digit) - 48),
                        }
                        i += 1;
                        if i >= length || !(data[i] > 0x2F && data[i] < 0x3C) {
                            break;
                        }
                    }
                    i -= 1;
                }
                Action::Collect => {
                    self.collect = self.collect.wrapping_shl(8) | code;
                }
                Action::EscDispatch => {
                    handler.esc(self.collect, code);
                    handler.reset_join_state();
                }
                Action::Clear => self.clear(),
                Action::DcsHook | Action::DcsPut => {}
                Action::DcsUnhook => {
                    if code == 0x1B {
                        next = State::Escape;
                    }
                    self.clear();
                    handler.reset_join_state();
                }
                Action::OscStart => {
                    self.osc.clear();
                    self.osc_limited = false;
                }
                Action::OscPut => {
                    if !self.osc_limited
                        && let Some(ch) = char::from_u32(code)
                    {
                        self.osc.push(ch);
                        // xterm.js `PAYLOAD_LIMIT`: drop the payload instead of growing forever.
                        if self.osc.len() > OSC_PAYLOAD_LIMIT {
                            self.osc = String::new();
                            self.osc_limited = true;
                        }
                    }
                }
                Action::OscEnd => {
                    let payload = std::mem::take(&mut self.osc);
                    let success = code != 0x18 && code != 0x1A && !self.osc_limited;
                    self.osc_limited = false;
                    handler.osc(&payload, success);
                    if code == 0x1B {
                        next = State::Escape;
                    }
                    self.clear();
                    handler.reset_join_state();
                }
            }
            self.state = next;
            i += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Utf8Decoder;

    fn decode(chunks: &[&[u8]]) -> Vec<u32> {
        let mut decoder = Utf8Decoder::default();
        let mut out = Vec::new();
        for chunk in chunks {
            decoder.decode(chunk, &mut out);
        }
        out
    }

    #[test]
    fn partial_sequences_join_across_writes() {
        assert_eq!(decode(&[&[0xF0, 0x9F], &[0x91, 0xA9]]), vec![0x1F469]);
        assert_eq!(decode(&[&[0xC3], &[0xA9]]), vec![0xE9]);
    }

    #[test]
    fn invalid_input_and_the_byte_order_mark_are_dropped() {
        assert_eq!(
            decode(&[&[0xFF, b'a', 0xEF, 0xBB, 0xBF, b'b']]),
            vec![0x61, 0x62]
        );
    }

    #[test]
    fn a_zero_joiner_split_over_three_writes_is_lost_as_in_xterm() {
        // U+200D is E2 80 8D. xterm rebuilds the buffered bytes only up to a continuation byte whose low six bits
        // are zero, so the sequence cannot complete; the gate compares against xterm at the same chunking.
        assert_eq!(decode(&[&[0xE2], &[0x80], &[0x8D], b"x"]), vec![0x78]);
        assert_eq!(decode(&[&[0xE2, 0x80, 0x8D]]), vec![0x200D]);
    }
}
