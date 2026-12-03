use crate::style::Theme;
use crate::telemetry;

use super::render::{join_columns, truncate};

pub(super) struct RecommendationView {
    pub(super) selected: usize,
    pub(super) detail_scroll: usize,
    pub(super) show_detail: bool,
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
            _ if action.can_choose_raw() => "Enter: try outline · R: try raw",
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

pub(super) fn page_down_offset(offset: usize, content_lines: usize, viewport: usize) -> usize {
    offset
        .saturating_add(10)
        .min(content_lines.saturating_sub(viewport))
}

pub(super) fn render_recommendations_tab(
    t: &Theme,
    w: usize,
    view: RecommendationView,
    report: &telemetry::RecommendationReport,
    body: &mut Vec<String>,
) {
    let RecommendationView {
        selected,
        detail_scroll,
        show_detail,
        viewport,
    } = view;
    let selected = selected.min(report.actions.len().saturating_sub(1));
    if w >= 108 {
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
            let title = truncate(&rec.title, list_w.saturating_sub(4));
            let title = if idx == selected {
                t.cyan(&title)
            } else {
                title
            };
            list.push(format!(" {marker} {title}"));
        }
        append_working_well(t, &mut list, &report.working_well, list_w);

        let detail = report
            .actions
            .get(selected)
            .map(|rec| recommendation_detail_lines(t, rec, detail_w))
            .unwrap_or_else(|| vec![t.dim("No recommendation selected.")]);
        let visible_list: Vec<String> = list.into_iter().skip(selected).take(viewport).collect();
        let detail_scroll = detail_scroll.min(detail.len().saturating_sub(viewport));
        let visible_detail: Vec<String> = detail
            .into_iter()
            .skip(detail_scroll)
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
        append_working_well(t, body, &report.working_well, w);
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
            let title = truncate(&rec.title, w.saturating_sub(5));
            let title = if idx == selected {
                t.cyan(&title)
            } else {
                title
            };
            body.push(format!(" {marker} {title}"));
        }
        append_working_well(t, body, &report.working_well, w);
    }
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

fn wrap_words(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        if !line.is_empty() && line.chars().count() + 1 + word.chars().count() > width {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}
