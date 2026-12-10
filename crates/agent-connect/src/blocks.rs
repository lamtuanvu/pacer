//! Managed text blocks between marker lines, as `src/install/blocks.ts`.
use pacer_foundation::api::CoreError;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BlockStyle {
    Md,
    Hash,
}

impl BlockStyle {
    pub fn marks(self) -> (&'static str, &'static str) {
        match self {
            Self::Md => ("<!-- >>> pacer >>> -->", "<!-- <<< pacer <<< -->"),
            Self::Hash => ("# >>> pacer >>>", "# <<< pacer <<<"),
        }
    }
}

pub fn block_text(body: &str, style: BlockStyle) -> String {
    let (open, close) = style.marks();
    format!("{open}\n{}\n{close}\n", body.trim_end_matches('\n'))
}

fn find_block(text: &str, style: BlockStyle) -> Result<Option<(usize, usize)>, CoreError> {
    let (open, close) = style.marks();
    let Some(start) = text.find(open) else {
        return Ok(None);
    };
    let Some(closing) = text[start..].find(close).map(|i| i + start) else {
        return Err(crate::conflict(format!("unmatched open marker: {open}")));
    };
    let mut end = closing + close.len();
    if text[end..].starts_with('\n') {
        end += 1;
    }
    Ok(Some((start, end)))
}

pub fn has_block(text: &str, style: BlockStyle) -> bool {
    find_block(text, style).ok().flatten().is_some()
}

pub fn upsert_block(text: &str, body: &str, style: BlockStyle) -> Result<String, CoreError> {
    let block = block_text(body, style);
    if let Some((start, end)) = find_block(text, style)? {
        return Ok(format!("{}{block}{}", &text[..start], &text[end..]));
    }
    if text.is_empty() {
        return Ok(block);
    }
    let gap = if text.ends_with('\n') { "\n" } else { "\n\n" };
    Ok(format!("{text}{gap}{block}"))
}

pub fn remove_block(text: &str, style: BlockStyle) -> Result<String, CoreError> {
    let Some((start, end)) = find_block(text, style)? else {
        return Ok(text.to_string());
    };
    let before = &text[..start];
    let rest = &text[end..];
    if rest.is_empty() && before.ends_with("\n\n") {
        return Ok(before[..before.len() - 1].to_string());
    }
    Ok(format!("{before}{rest}"))
}
