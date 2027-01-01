use crate::style::Theme;
use crate::telemetry;

use super::render::join_columns;
use crate::style::{truncate_ansi, wrap_words};

pub(super) struct RecommendationView {
    pub(super) selected: usize,
    pub(super) scroll: usize,
    pub(super) show_detail: bool,
    pub(super) wide: bool,
    pub(super) viewport: usize,
}

pub(super) fn recommendation_detail_lines(
    t: &Theme,
    rec: &telemetry::Recommendation,
    width: usize,
) -> Vec<String> {
    let text_width = width.saturating_sub(2);
    let mut detail = vec![t.bold(&rec.title), String::new(), t.dim("Why it appeared:")];
    detail.extend(
        wrap_words(&rec.evidence, text_width)
            .into_iter()
            .map(|line| format!("  {line}")),
    );
    if let Some(next_step) = &rec.next_step {
        detail.push(String::new());
        detail.push(t.dim("Next step:"));
        detail.extend(
            wrap_words(next_step, text_width)
                .into_iter()
                .map(|line| format!("  {}", t.cyan(&line))),
        );
    }
    if let Some(action) = &rec.action {
        let keys = match action {
            telemetry::RecommendationAction::InspectMisses => "Enter: open Misses",
            _ => "Enter: apply",
        };
        detail.push(String::new());
        if let telemetry::RecommendationAction::Config(action) = action {
            let path: String = action
                .target()
                .to_string_lossy()
                .chars()
                .filter(|c| !c.is_control())
                .collect();
            detail.push(t.dim(&format!("Config: {path}")));
        }
        detail.push(t.cyan(keys));
    }
    detail
}

/// Returns the steps of the scroll that move only the details, before the whole tab moves.
pub(super) fn render_recommendations_tab(
    t: &Theme,
    w: usize,
    view: RecommendationView,
    report: &telemetry::RecommendationReport,
    body: &mut Vec<String>,
) -> usize {
    let RecommendationView {
        selected,
        scroll,
        show_detail,
        wide,
        viewport,
    } = view;
    let mut inner = 0;
    let selected = selected.min(report.actions.len().saturating_sub(1));
    if wide {
        let list_w = (w / 3).clamp(32, 44);
        let detail_w = w.saturating_sub(list_w + 3);
        let mut list = vec![t.bold(&format!("Recommendations ({})", report.actions.len()))];
        if report.actions.is_empty() {
            list.push(t.dim("  No recommendations for this window."));
        }
        for (idx, rec) in report.actions.iter().enumerate() {
            let marker = if idx == selected {
                t.cyan("›")
            } else {
                " ".to_string()
            };
            let title = truncate_ansi(&rec.title, list_w.saturating_sub(4));
            let title = if idx == selected {
                t.cyan(&title)
            } else {
                title
            };
            list.push(format!(" {marker} {title}"));
        }

        let detail = report
            .actions
            .get(selected)
            .map(|rec| recommendation_detail_lines(t, rec, detail_w))
            .unwrap_or_else(|| vec![t.dim("No recommendation selected.")]);
        let visible_list: Vec<String> = list.into_iter().skip(selected).take(viewport).collect();
        inner = detail.len().saturating_sub(viewport);
        let visible_detail: Vec<String> = detail
            .into_iter()
            .skip(scroll.min(inner))
            .take(viewport)
            .collect();
        body.extend(join_columns(&visible_list, &visible_detail, list_w, 3));
    } else if show_detail && let Some(rec) = report.actions.get(selected) {
        body.push(t.bold(&format!(
            "Recommendation {}/{}",
            selected + 1,
            report.actions.len()
        )));
        body.push(String::new());
        body.extend(recommendation_detail_lines(t, rec, w));
    } else {
        body.push(t.bold(&format!("Recommendations ({})", report.actions.len())));
        if report.actions.is_empty() {
            body.push(t.dim("  No recommendations for this window."));
        }
        for (idx, rec) in report.actions.iter().enumerate() {
            let marker = if idx == selected {
                t.cyan("›")
            } else {
                " ".to_string()
            };
            let title = truncate_ansi(&rec.title, w.saturating_sub(5));
            let title = if idx == selected {
                t.cyan(&title)
            } else {
                title
            };
            body.push(format!(" {marker} {title}"));
        }
    }
    append_rest(t, w, report, body);
    inner
}

/// Every recommendation with its details, without the key that applies it.
pub(super) fn render_all_recommendations(
    t: &Theme,
    w: usize,
    report: &telemetry::RecommendationReport,
    body: &mut Vec<String>,
) {
    body.push(t.bold(&format!("Recommendations ({})", report.actions.len())));
    if report.actions.is_empty() {
        body.push(t.dim("  No recommendations for this window."));
    }
    for rec in &report.actions {
        body.push(String::new());
        let mut detail = recommendation_detail_lines(t, rec, w);
        if rec.action.is_some() {
            detail.pop(); // the key that applies it
        }
        while detail.last().is_some_and(String::is_empty) {
            detail.pop();
        }
        body.extend(detail);
    }
    append_rest(t, w, report, body);
}

/// What follows the recommendations.
fn append_rest(
    t: &Theme,
    w: usize,
    report: &telemetry::RecommendationReport,
    body: &mut Vec<String>,
) {
    append_working_well(t, body, &report.working_well, w);
    if !report.collecting.is_empty() {
        body.push(String::new());
        body.push(t.bold("Collecting data"));
        for trial in &report.collecting {
            body.extend(wrap_words(trial, w.saturating_sub(2)));
        }
    }
    if !report.completed.is_empty() {
        body.push(String::new());
        body.push(t.bold("Trial results"));
        for trial in &report.completed {
            body.extend(wrap_words(trial, w.saturating_sub(2)));
        }
    }
}

fn append_working_well(
    t: &Theme,
    body: &mut Vec<String>,
    items: &[telemetry::Recommendation],
    width: usize,
) {
    if items.is_empty() {
        return;
    }
    body.push(String::new());
    body.push(t.bold("Working well:"));
    for item in items {
        let line = format!("{}: {}", item.title, item.evidence);
        body.extend(
            wrap_words(&line, width.saturating_sub(2))
                .into_iter()
                .map(|line| format!("  {}", t.green(&line))),
        );
    }
}
