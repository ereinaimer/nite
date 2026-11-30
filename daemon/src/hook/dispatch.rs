use std::sync::Arc;
use tracing::{debug, trace};

use crate::injector;
use crate::platform::spinner_renderer::OsSpinnerRenderer;

#[cfg(not(target_os = "linux"))]
pub(super) fn clear_undo_state(state: &nite_core::engine::EngineState) {
    state.clear_undo_state();
}

#[cfg(not(target_os = "linux"))]
pub(super) fn take_active_undo_state(
    state: &nite_core::engine::EngineState,
) -> Option<(String, usize)> {
    state
        .take_active_undo_state()
        .map(|undo| (undo.trigger_string, undo.output_length))
}

#[cfg(not(target_os = "linux"))]
pub(super) fn spawn_undo_dispatch(trigger_string: String, output_length: usize) {
    injector::spawn_guarded_injection_thread("nite-undo-disp", move || {
        injector::inject_undo(trigger_string, output_length);
    });
}

pub(crate) fn spawn_expansion_dispatch(
    expansion: nite_core::engine::ExpansionResult,
    spinner_style: nite_core::settings::SpinnerStyle,
    state: Arc<nite_core::engine::EngineState>,
) {
    injector::spawn_guarded_injection_thread("nite-exp-disp", move || {
        dispatch_expansion_with(
            expansion,
            spinner_style,
            state,
            crate::injector::inject_expansion,
            launch_follow_up,
        );
    });
}

pub(crate) fn spawn_completion_rewrite_dispatch(
    rewrite: nite_core::engine::CompletionRewrite,
    spinner_style: nite_core::settings::SpinnerStyle,
) {
    injector::spawn_guarded_injection_thread("nite-comp-rw", move || {
        dispatch_completion_rewrite_with(rewrite, spinner_style, crate::injector::inject_expansion);
    });
}

pub(crate) fn spawn_placeholder_injection_dispatch(
    placeholder: String,
    spinner_style: nite_core::settings::SpinnerStyle,
) {
    injector::spawn_guarded_injection_thread("nite-placeholder", move || {
        crate::injector::inject_expansion(
            vec![nite_core::engine::variables::ExpansionStep::Text(
                placeholder,
            )],
            0,
            spinner_style,
        );
    });
}

pub(super) fn dispatch_completion_rewrite_with<I>(
    rewrite: nite_core::engine::CompletionRewrite,
    spinner_style: nite_core::settings::SpinnerStyle,
    inject: I,
) where
    I: FnOnce(
        Vec<nite_core::engine::variables::ExpansionStep>,
        usize,
        nite_core::settings::SpinnerStyle,
    ) -> crate::injector::InjectionReport,
{
    let nite_core::engine::CompletionRewrite {
        delete_count,
        replacement,
    } = rewrite;
    trace!(
        delete_count,
        replacement_chars = replacement.chars().count(),
        "Starting completion rewrite dispatch"
    );
    let injection = inject(
        vec![nite_core::engine::variables::ExpansionStep::Text(
            replacement,
        )],
        delete_count,
        spinner_style,
    );
    trace!(
        delete_count,
        completed = injection.completed,
        output_chars = injection.successful_chars,
        "Finished completion rewrite dispatch"
    );
}

pub(crate) fn dispatch_expansion_with<I, L>(
    expansion: nite_core::engine::ExpansionResult,
    spinner_style: nite_core::settings::SpinnerStyle,
    state: Arc<nite_core::engine::EngineState>,
    inject_expansion: I,
    launch_follow_up_fn: L,
) where
    I: FnOnce(
        Vec<nite_core::engine::variables::ExpansionStep>,
        usize,
        nite_core::settings::SpinnerStyle,
    ) -> crate::injector::InjectionReport,
    L: FnOnce(Option<nite_core::engine::ExpansionFollowUp>, nite_core::settings::SpinnerStyle),
{
    let nite_core::engine::ExpansionResult {
        delete_count,
        steps,
        trigger,
        undo_trigger,
        is_calculation,
        stat_kind,
        track_usage,
        follow_up,
    } = expansion;
    let step_count = steps.len();
    let has_follow_up = follow_up.is_some();

    let is_dynamic = is_calculation
        || steps.iter().any(|s| {
            matches!(
                s,
                nite_core::engine::variables::ExpansionStep::Script(..)
                    | nite_core::engine::variables::ExpansionStep::InlineRun(..)
            )
        });
    let expansion_type = if is_dynamic {
        crate::engine::quota_guard::ExpansionType::Dynamic
    } else {
        crate::engine::quota_guard::ExpansionType::Text
    };

    if !crate::engine::quota_guard::QuotaGuard::global().can_expand() {
        if !crate::engine::quota_guard::QuotaGuard::global().is_authenticated() {
            tracing::debug!("Please log in to use Nite.");
        } else {
            tracing::warn!("Expansion dropped: Weekly quota exhausted");
        }
        return;
    }

    state.clear_undo_state();

    if !has_follow_up && let Some(undo_trig) = &undo_trigger {
        let expected_output_chars: usize = steps
            .iter()
            .map(|s| {
                if let nite_core::engine::variables::ExpansionStep::Text(t) = s {
                    t.chars().count()
                } else {
                    0
                }
            })
            .sum();
        if expected_output_chars > 0 {
            state.set_undo_state(undo_trig.clone(), expected_output_chars);
            let expanded_text = steps
                .iter()
                .filter_map(|s| {
                    if let nite_core::engine::variables::ExpansionStep::Text(t) = s {
                        Some(t.clone())
                    } else {
                        None
                    }
                })
                .collect::<String>();
            state.register_case_cycle(expanded_text);
        }
    }

    trace!(
        delete_count,
        step_count, has_follow_up, track_usage, "Starting expansion dispatch"
    );
    let is_silent_script = steps.iter().any(|s| match s {
        nite_core::engine::variables::ExpansionStep::Script(m)
        | nite_core::engine::variables::ExpansionStep::InlineRun(m, _) => {
            m.behavior == nite_core::engine::shell::ScriptBehavior::Silent
        }
        _ => false,
    });
    let (content, words_count) = if is_silent_script {
        (None, Some(0))
    } else {
        let mut text_buf = String::new();
        for s in &steps {
            if let nite_core::engine::variables::ExpansionStep::Text(t) = s {
                text_buf.push_str(t);
            }
        }
        if text_buf.is_empty() {
            let script_content: Option<String> = steps.iter().find_map(|s| match s {
                nite_core::engine::variables::ExpansionStep::Script(m)
                | nite_core::engine::variables::ExpansionStep::InlineRun(m, _)
                    if m.behavior == nite_core::engine::shell::ScriptBehavior::Inline =>
                {
                    nite_core::engine::shell::decompress(&m.compressed_content).ok()
                }
                _ => None,
            });
            match script_content {
                Some(sc) => {
                    let wc = if sc.trim().is_empty() {
                        None
                    } else {
                        Some(nite_core::stats::count_words(&sc))
                    };
                    (Some(sc), wc)
                }
                None => (None, None),
            }
        } else {
            let wc = if text_buf.trim().is_empty() {
                None
            } else {
                Some(nite_core::stats::count_words(&text_buf))
            };
            (Some(text_buf), wc)
        }
    };
    let injection = inject_expansion(steps, delete_count, spinner_style);
    trace!(
        delete_count,
        step_count,
        completed = injection.completed,
        output_chars = injection.successful_chars,
        has_follow_up,
        "Finished expansion dispatch"
    );
    if injection.completed {
        crate::engine::quota_guard::QuotaGuard::global().deplete(expansion_type);
        if follow_up.is_none()
            && injection.successful_chars > 0
            && let Some(undo_trigger) = undo_trigger
        {
            state.refresh_undo_state(&undo_trigger, injection.successful_chars);
        }
    } else {
        tracing::warn!("Expansion incomplete or aborted; quota not deducted");
    }
    launch_follow_up_fn(follow_up, spinner_style);

    if track_usage && stat_kind != nite_core::db::crud::TriggerStatKind::InlineAi {
        let app = crate::platform::capture_active_app();
        nite_core::db::crud::record_trigger_stat(nite_core::db::crud::TriggerStatEvent {
            trigger_id: None,
            trigger: Some(trigger.clone()),
            trigger_chars: trigger.chars().count(),
            success: injection.completed,
            output_chars: if is_silent_script {
                0
            } else {
                injection.successful_chars
            },
            kind: if is_calculation {
                nite_core::db::crud::TriggerStatKind::Calculation
            } else {
                stat_kind
            },
            wpm: None,
            app,
            words_count,
            content,
        });
    }
}

pub(super) fn launch_follow_up(
    follow_up: Option<nite_core::engine::ExpansionFollowUp>,
    spinner_style: nite_core::settings::SpinnerStyle,
) {
    let Some(runtime_handle) = crate::TOKIO_HANDLE.get().cloned() else {
        tracing::error!("Tokio runtime not initialized; skipping follow-up dispatch");
        return;
    };
    if let Some(nite_core::engine::ExpansionFollowUp::InlineAi {
        prompt,
        system_prompt_override,
    }) = follow_up
    {
        debug!("Starting inline AI follow-up dispatch");
        let injection_guard = crate::injector::InjectionFlagGuard::begin();

        let spinner_handle = nite_core::utils::spinner::spawn_async(
            spinner_style,
            OsSpinnerRenderer::default(),
            &runtime_handle,
        );
        runtime_handle.spawn(async move {
            let _guard = injection_guard;
            crate::engine::ai::stream::run_inline_ai_stream(
                prompt,
                system_prompt_override,
                spinner_handle,
            )
            .await;
            debug!("Finished inline AI follow-up dispatch");
        });
        return;
    }

    if let Some(nite_core::engine::ExpansionFollowUp::AiTransformer {
        template_with_markers,
    }) = follow_up
    {
        debug!("Starting AI transformer follow-up dispatch");
        let injection_guard = crate::injector::InjectionFlagGuard::begin();

        let spinner_handle = nite_core::utils::spinner::spawn_async(
            spinner_style,
            OsSpinnerRenderer::default(),
            &runtime_handle,
        );
        runtime_handle.spawn(async move {
            let _guard = injection_guard;
            crate::engine::ai::stream::run_ai_transformer_stream(
                template_with_markers,
                spinner_handle,
            )
            .await;
            debug!("Finished AI transformer follow-up dispatch");
        });
    }
}
