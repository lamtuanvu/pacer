//! A human step's `question.link.canvas` (`resolveQuestionLink` of `src/workflow/questions.ts`):
//! the template resolved against the run's step results when the question is raised. A value
//! that is not a canvas project id (`cnv_...`) fails the step start.
use crate::schema::HumanStep;
use crate::template::{RenderScope, resolve_text};
use pacer_foundation::api::{Code, CoreError};

/// What a canvas project id looks like (the canvas store's ids): the frame checks the shape
/// only; whether the project is open is the client's business.
pub fn is_canvas_id(text: &str) -> bool {
    text.strip_prefix("cnv_").is_some_and(|rest| {
        (1..=64).contains(&rest.len()) && rest.bytes().all(|b| b.is_ascii_alphanumeric())
    })
}

/// The step's link resolved against `scope`, or `None` when it has none.
pub fn resolve(step: &HumanStep, scope: &RenderScope) -> Result<Option<String>, CoreError> {
    let Some(link) = &step.question.link else {
        return Ok(None);
    };
    let resolved = resolve_text(&link.canvas, scope);
    if let Some(canvas) = resolved.as_deref().filter(|c| is_canvas_id(c)) {
        return Ok(Some(canvas.to_owned()));
    }
    let shown: String = crate::js::utf16_prefix(&resolved.unwrap_or_default(), 80);
    Err(CoreError::new(
        Code::InvalidInput,
        format!(
            "step '{}': question.link.canvas resolves to {}, which is not a canvas project id (cnv_...)",
            scope.step_id,
            serde_json::to_string(&shown).unwrap_or_default()
        ),
    ))
}
