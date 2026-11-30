use super::evaluator::ExpansionFollowUp;
use crate::engine::evaluator::ExpansionResult;
use crate::engine::variables::ExpansionStep;
use crate::stats::TriggerStatKind;
pub(crate) fn stat_kind_for_steps(
    is_calculation: bool,
    steps: &[ExpansionStep],
) -> TriggerStatKind {
    if is_calculation {
        return TriggerStatKind::Calculation;
    }

    if matches!(steps, [ExpansionStep::Script(_)]) {
        return TriggerStatKind::Script;
    }

    TriggerStatKind::Snippet
}

impl crate::engine::evaluator::Evaluator {
    pub(crate) fn evaluate_buffer_for_expansion_lazy(
        &mut self,
        window: &crate::engine::catalog::WindowResolver,
        mut fetch_window: Option<impl FnOnce() -> Option<crate::engine::catalog::ActiveWindowInfo>>,
    ) -> Option<ExpansionResult> {
        let emoji_trigger = ':';
        let instant_expand = self
            .state
            .instant_expand
            .load(std::sync::atomic::Ordering::Relaxed);

        // Try inline unit conversion fallback (disabled in instant expand mode)
        if !instant_expand && let Some(word) = self.buffer.extract_tail_word() {
            // Try inline color conversion (compact syntax) first
            if let Some(result_text) = crate::engine::conversion::convert_color(&word) {
                let delete_count = word.chars().count();
                self.buffer.clear();
                return Some(ExpansionResult {
                    delete_count,
                    steps: vec![ExpansionStep::Text(result_text)],
                    trigger: word.clone(),
                    undo_trigger: Some(word),
                    is_calculation: true,
                    stat_kind: TriggerStatKind::Calculation,
                    track_usage: true,
                    follow_up: None,
                });
            }

            let (cleaned_word, intervals) = crate::engine::comma::preprocess(&word);
            if crate::engine::conversion::is_conversion_pattern(&cleaned_word)
                && let Some(result_text) =
                    crate::engine::conversion::convert(&cleaned_word, &self.state)
            {
                let to_unit = cleaned_word.rsplit('=').next().unwrap_or("");
                // Indian currency targets (INR/BDT) use lakh/crore
                // grouping once the result reaches 1,000; revisit if other
                // locales need target-driven grouping.
                let needs_indian_grouping =
                    crate::engine::conversion::currency::is_indian_currency_code(to_unit)
                        && result_text
                            .chars()
                            .take_while(|c| {
                                c.is_ascii_digit() || *c == '.' || *c == '+' || *c == '-'
                            })
                            .collect::<String>()
                            .parse::<f64>()
                            .is_ok_and(|n| n.abs() >= 1000.0);
                let formatted = if needs_indian_grouping {
                    crate::engine::comma::format_result(&result_text, &[3, 2])
                } else if let Some(ref ivs) = intervals {
                    crate::engine::comma::format_result(&result_text, ivs)
                } else {
                    result_text
                };
                let delete_count = word.chars().count();
                self.buffer.clear();
                return Some(ExpansionResult {
                    delete_count,
                    steps: vec![ExpansionStep::Text(formatted)],
                    trigger: word.clone(),
                    undo_trigger: Some(word),
                    is_calculation: true,
                    stat_kind: TriggerStatKind::Calculation,
                    track_usage: true,
                    follow_up: None,
                });
            }
        }

        if !instant_expand
            && let Some(word) = self.buffer.extract_trigger_word(emoji_trigger)
            && let Some(emoji_char) = crate::engine::emoji::lookup_emoji(&word)
        {
            let delete_count = 1 + word.chars().count();
            self.buffer.clear();
            return Some(ExpansionResult {
                delete_count,
                steps: vec![ExpansionStep::Text(emoji_char)],
                trigger: word.clone(),
                undo_trigger: Some(format!("{}{}", emoji_trigger, word)),
                is_calculation: false,
                stat_kind: TriggerStatKind::Snippet,
                track_usage: true,
                follow_up: None,
            });
        }

        if let Some(longest) = self
            .buffer
            .extract_longest_suffix_candidate_with_cap(self.state.max_suffix_scan_len())
        {
            let mut prev_char: Option<char> = None;
            for (idx, ch) in longest.char_indices() {
                let is_boundary = if idx == 0 {
                    true
                } else {
                    prev_char.is_none_or(|c| !c.is_alphanumeric())
                };
                prev_char = Some(ch);

                if !is_boundary {
                    continue;
                }

                let candidate = &longest[idx..];
                let check_action = |kw: &str| {
                    self.state.source.has_action(kw)
                        || (kw.chars().any(char::is_uppercase)
                            && self.state.source.has_action(&kw.to_lowercase()))
                };
                let has_action = !instant_expand
                    || check_action(candidate)
                    || candidate
                        .split_once(';')
                        .map(|(base, _)| base.trim())
                        .is_some_and(|base| !base.is_empty() && check_action(base));

                if has_action
                    && let Some(expansion) = self.state.fetch_expansion_no_date_fallback_lazy(
                        candidate,
                        window,
                        fetch_window.take(),
                    )
                {
                    let delete_count = candidate.chars().count();
                    let stat_kind = stat_kind_for_steps(expansion.is_calculation, &expansion.steps);
                    self.buffer.clear();
                    if let Some(template) = expansion.ai_transformer_template {
                        let initial_text = self.get_initial_spinner_text(&template);
                        return Some(ExpansionResult {
                            delete_count,
                            steps: vec![ExpansionStep::Text(initial_text)],
                            trigger: candidate.to_string(),
                            undo_trigger: None,
                            is_calculation: false,
                            stat_kind: TriggerStatKind::InlineAi,
                            track_usage: true,
                            follow_up: Some(ExpansionFollowUp::AiTransformer {
                                template_with_markers: template,
                            }),
                        });
                    }

                    let undo_trigger = self.undo_trigger_for_steps(candidate, &expansion.steps);

                    return Some(ExpansionResult {
                        delete_count,
                        steps: expansion.steps,
                        trigger: candidate.to_string(),
                        undo_trigger,
                        is_calculation: expansion.is_calculation,
                        stat_kind,
                        track_usage: true,
                        follow_up: None,
                    });
                }
            }
        }

        // Regex matching fallback — skip allocation if no regex patterns loaded
        if !self.state.regex_catalog.is_empty() {
            let buf_str = self.buffer.buffer_string();
            if let Some((keyword, action, captures)) =
                self.state
                    .match_regex_action_lazy(&buf_str, window, fetch_window.take())
            {
                use crate::engine::catalog::expand_trigger_action_with_args;
                use crate::engine::variables::ArgMap;

                let arg_map = ArgMap {
                    positional: captures,
                    ..Default::default()
                };

                if let Some(expansion) = expand_trigger_action_with_args(action, &arg_map, &keyword)
                {
                    let delete_count = keyword.chars().count();
                    let stat_kind = stat_kind_for_steps(expansion.is_calculation, &expansion.steps);
                    self.buffer.clear();

                    if let Some(template) = expansion.ai_transformer_template {
                        let initial_text = self.get_initial_spinner_text(&template);
                        return Some(ExpansionResult {
                            delete_count,
                            steps: vec![ExpansionStep::Text(initial_text)],
                            trigger: keyword.clone(),
                            undo_trigger: None,
                            is_calculation: false,
                            stat_kind: TriggerStatKind::InlineAi,
                            track_usage: true,
                            follow_up: Some(ExpansionFollowUp::AiTransformer {
                                template_with_markers: template,
                            }),
                        });
                    }

                    let undo_trigger = self.undo_trigger_for_steps(&keyword, &expansion.steps);

                    return Some(ExpansionResult {
                        delete_count,
                        steps: expansion.steps,
                        trigger: keyword,
                        undo_trigger,
                        is_calculation: expansion.is_calculation,
                        stat_kind,
                        track_usage: true,
                        follow_up: None,
                    });
                }
            }
        }

        if !instant_expand && let Some(result) = self.check_all_inline_fallbacks() {
            self.buffer.clear();
            return Some(result);
        }

        None
    }
}
