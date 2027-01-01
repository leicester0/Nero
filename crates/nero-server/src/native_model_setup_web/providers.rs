//! Actual shared browser provider/model settings, also used by a native
//! system WebView shell. No provider request, credential form, automatic
//! selection or unsupported remote capability. Existing selected owner
//! Flow, model admission, native claims and restart latch are reused.
use super::*;
use nero_config::provider_model_setup::{
    self, ManagedProviderView, ProviderChange, ProviderSetupError,
};
use std::fmt::Write as _;

fn provider_error(err: ProviderSetupError) -> Response {
    let status = match err {
        ProviderSetupError::Invalid => StatusCode::BAD_REQUEST,
        ProviderSetupError::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::CONFLICT,
    };
    (status, err.message()).into_response()
}
fn accepts(flow: &Flow, id: &str, state: &HttpServerState, save: bool) -> bool {
    flow.selected_db.is_some()
        && flow.pending.as_ref().is_some_and(|p| {
            p.id == id
                && p.expires > Instant::now()
                && flow.selected_db.as_ref() == Some(&p.scope.db)
                && p.selected.is_none()
                && Scope::current(state).is_some_and(|scope| scope == p.scope)
                && match (&p.phase, save) {
                    (Phase::ProviderIntent(s), false) => s.still_current(&state.nero_home),
                    (Phase::ProviderSave(r), true) => r.still_current(&state.nero_home),
                    _ => false,
                }
        })
}
fn current_after_frame(
    state: &HttpServerState,
    id: &str,
    save: bool,
    response: Response,
) -> Response {
    let Ok(mut flow) = state.native_model_setup.lock() else {
        return conflict();
    };
    if !accepts(&flow, id, state, save) {
        if flow.pending.as_ref().is_some_and(|p| p.id == id) {
            flow.pending = None;
        }
        return conflict();
    }
    response
}
fn form(out: &mut String, id: &str, action: &str, provider: &str, fields: &str, button: &str) {
    let _ = write!(
        out,
        r#"<form method="post" action="/native/settings/providers/review" class="model-setup-form"><input type="hidden" name="provider_intent" value="{}"><input type="hidden" name="provider_action" value="{}"><input type="hidden" name="provider_id" value="{}">{}<button type="submit">{}</button></form>"#,
        escape(id),
        escape(action),
        escape(provider),
        fields,
        escape(button)
    );
}
fn model_input(name: &str, label: &str, value: &str) -> String {
    format!(
        r#"<label>{}<input name="{}" maxlength="128" required autocomplete="off" value="{}"></label>"#,
        escape(label),
        escape(name),
        escape(value)
    )
}
fn render_rows(out: &mut String, entries: &[ManagedProviderView]) {
    out.push_str("<ul>");
    for p in entries {
        let _ = write!(
            out,
            "<li><strong>{}</strong> · http://127.0.0.1:{}/v1<ul>",
            escape(&p.id),
            p.port
        );
        for m in &p.models {
            let _ = write!(
                out,
                "<li>{}{}</li>",
                escape(m),
                if p.selected.as_ref() == Some(m) {
                    " (selected)"
                } else {
                    ""
                }
            );
        }
        out.push_str("</ul></li>");
    }
    out.push_str("</ul>");
}
pub(super) async fn page(State(state): State<HttpServerState>) -> Response {
    if !available(&state) {
        return absent();
    }
    let _admission = match crate::native_mode_admission::lock(&state) {
        Ok(g) => g,
        Err(r) => return r,
    };
    crate::native_reviewed_agent_web::leave_view(&state);
    crate::native_utc_web::leave_view(&state);
    native_web::clear_panels(&state);
    if !crate::native_reviewed_agent_web::no_pending_memory_receipt(&state)
        || state.native_skill_receipts.blocked()
    {
        return frame(
            &state,
            r#"<section class="card"><h2>Providers &amp; models unavailable</h2><p>Acknowledge the pending operation in its original profile before changing model settings.</p></section>"#,
        );
    }
    let Some(scope) = Scope::current(&state) else {
        return conflict();
    };
    let selection = match provider_model_setup::providers(&state.nero_home) {
        Ok(s) => s,
        Err(e) => return provider_error(e),
    };
    let Some(entries) = selection.entries(&state.nero_home) else {
        return conflict();
    };
    let id = uuid::Uuid::new_v4().to_string();
    let mut out = String::from(
        r#"<section class="card model-setup-card provider-overview"><h2>Local providers</h2><p>Manage named local Ollama and OpenAI-compatible endpoints and their exact model IDs. Configured, not tested. No model discovery, download or connection is performed. The local endpoint may relay requests elsewhere. HTTPS cloud/provider credentials and direct cloud Agent setup are not supported by this manager yet.</p><p>Add and edit do not automatically select a model. Every change needs separate review and a local Nero server restart. Existing manually configured providers are not modified by this manager.</p><a href="/native/settings/model?section=models">Current local model settings</a></section>"#,
    );
    if restart_required(&state) {
        out.push_str("<p role=\"status\">Model sending remains disabled until server restart.</p>");
    }
    let _ = write!(
        out,
        r#"<section class="card model-setup-card provider-add"><details><summary><span class="provider-plus" aria-hidden="true">+</span> Add provider</summary><form method="post" action="/native/settings/providers/review" class="model-setup-form"><input type="hidden" name="provider_intent" value="{}"><input type="hidden" name="provider_action" value="add_provider"><label>Provider alias (lowercase letters, numbers, hyphens)<input name="provider_id" placeholder="ollama" maxlength="32" required autocomplete="off"></label><label>Numeric loopback port<input name="port" inputmode="numeric" pattern="[0-9]{{1,5}}" maxlength="5" value="11434" required></label>{}<button type="submit">Review add provider</button></form></details></section>"#,
        escape(&id),
        model_input("model", "First exact model ID", "")
    );
    if entries.is_empty() {
        out.push_str(r#"<section class="card model-setup-card"><h2>No managed local providers</h2><p>Add a provider above, or open current local model settings. Manually configured providers are not listed here.</p></section>"#);
    }
    for p in entries {
        let _ = write!(
            out,
            r#"<section class="card model-setup-card provider-card"><header class="provider-card-heading"><div class="provider-identity"><span class="provider-symbol" aria-hidden="true"><svg viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.5"><rect x="3" y="3.5" width="14" height="5" rx="1.5"/><rect x="3" y="11.5" width="14" height="5" rx="1.5"/><path d="M6 6h.1M6 14h.1M9 6h5M9 14h5"/></svg></span><div><h2>{}</h2><p>Local OpenAI-compatible</p><p>http://127.0.0.1:{}/v1</p></div></div><span class="provider-configured">Configured, not tested</span></header><h3>Models</h3><ul class="provider-models">"#,
            escape(&p.id),
            p.port
        );
        for model in &p.models {
            let _ = write!(
                out,
                r#"<li class="provider-model-row"><div class="provider-model-identity"><strong>{}</strong>{}</div>"#,
                escape(model),
                if p.selected.as_ref() == Some(model) {
                    r#"<span class="provider-selected">Selected</span>"#
                } else {
                    ""
                }
            );
            let hidden = format!(
                r#"<input type="hidden" name="model" value="{}">"#,
                escape(model)
            );
            if p.selected.as_ref() != Some(model) {
                let _ = write!(out, r#"<details class="provider-actions"><summary aria-label="Actions for model {}"><span aria-hidden="true">⋯</span><span>Actions</span></summary><div class="provider-action-body">"#, escape(model));
                form(
                    &mut out,
                    &id,
                    "select_model",
                    &p.id,
                    &hidden,
                    "Review select model",
                );
                form(
                    &mut out,
                    &id,
                    "remove_model",
                    &p.id,
                    &hidden,
                    "Review remove model",
                );
                let rename = format!(
                    "{}{}",
                    hidden,
                    model_input("new_model", "New exact model ID", "")
                );
                form(
                    &mut out,
                    &id,
                    "rename_model",
                    &p.id,
                    &rename,
                    "Review edit model ID",
                );
                out.push_str("</div></details>");
            }
            out.push_str("</li>");
        }
        out.push_str(r#"</ul><details class="provider-actions provider-add-model"><summary><span class="provider-plus" aria-hidden="true">+</span> Add model</summary><div class="provider-action-body">"#);
        form(
            &mut out,
            &id,
            "add_model",
            &p.id,
            &model_input("model", "Exact model ID", ""),
            "Review add model",
        );
        out.push_str("</div></details>");
        if p.selected.is_none() {
            let _ = write!(out, r#"<details class="provider-actions provider-provider-actions"><summary aria-label="Actions for provider {}"><span aria-hidden="true">⋯</span> Provider actions</summary><div class="provider-action-body">"#, escape(&p.id));
            let fields = format!(
                r#"<label>New numeric loopback port<input name="port" inputmode="numeric" pattern="[0-9]{{1,5}}" maxlength="5" value="{}" required></label>"#,
                p.port
            );
            form(
                &mut out,
                &id,
                "edit_endpoint",
                &p.id,
                &fields,
                "Review edit provider",
            );
            form(
                &mut out,
                &id,
                "remove_provider",
                &p.id,
                "",
                "Review remove provider",
            );
            out.push_str("</div></details>");
        } else {
            out.push_str("<p>To change or remove the active provider or model, first review and select an alternative route.</p>");
        }
        out.push_str("</section>");
    }
    let Ok(mut flow) = state.native_model_setup.lock() else {
        return conflict();
    };
    if flow.selected_db.as_ref() != Some(&scope.db)
        || Scope::current(&state).is_none_or(|s| s != scope)
        || !selection.still_current(&state.nero_home)
    {
        return conflict();
    }
    flow.picker = None;
    flow.pending = Some(Pending {
        id: id.clone(),
        expires: Instant::now() + TTL,
        scope,
        phase: Phase::ProviderIntent(selection),
        selected: None,
    });
    drop(flow);
    let response = frame(&state, &out);
    current_after_frame(&state, &id, false, response)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ProviderForm {
    provider_intent: String,
    provider_action: String,
    provider_id: String,
    port: Option<u16>,
    model: Option<String>,
    new_model: Option<String>,
}
pub(super) async fn review(
    State(state): State<HttpServerState>,
    Form(form): Form<ProviderForm>,
) -> Response {
    if !available(&state) {
        return absent();
    }
    if !token_ok(&form.provider_intent) {
        return conflict();
    }
    let _review = match crate::native_mode_admission::reserve_non_skill_dispatch(&state) {
        Ok(l) => l,
        Err(r) => return r,
    };
    // Parse exact typed operation: never accept unrelated input, a key,
    // arbitrary URL, chat draft or path in this form.
    let ProviderForm {
        provider_intent,
        provider_action,
        provider_id,
        port,
        model,
        new_model,
    } = form;
    let mut flow = match state.native_model_setup.lock() {
        Ok(f) => f,
        Err(_) => return conflict(),
    };
    if !accepts(&flow, &provider_intent, &state, false) {
        return conflict();
    }
    let Some(pending) = flow.pending.take() else {
        return conflict();
    };
    let Phase::ProviderIntent(selection) = pending.phase else {
        return conflict();
    };
    let id = uuid::Uuid::new_v4().to_string();
    // First model selection and subsequent choices share actual existing
    // configured-route review, including on a no-current-model profile.
    if provider_action == "select_model" {
        let Some(model) = model else {
            return conflict();
        };
        if port.is_some() || new_model.is_some() {
            return conflict();
        }
        if !selection.entries(&state.nero_home).is_some_and(|entries| {
            entries
                .iter()
                .any(|p| p.id == provider_id && p.models.contains(&model))
        }) {
            return conflict();
        }
        let list = match local_model_setup::configured_models(&state.nero_home) {
            Ok(l) => l,
            Err(e) => return error(e),
        };
        let reviewed = match local_model_setup::review_configured_route(
            &state.nero_home,
            list,
            &format!("{provider_id}:{model}"),
        ) {
            Ok(r) => r,
            Err(e) => return error(e),
        };
        if pending.expires <= Instant::now()
            || !selection.still_current(&state.nero_home)
            || !reviewed.still_current(&state.nero_home)
            || Scope::current(&state).is_none_or(|s| s != pending.scope)
        {
            return conflict();
        }
        let out = format!(
            r#"<section class="card model-setup-card"><h2>Review exact configured model change</h2><dl><dt>Model</dt><dd>{}</dd><dt>Selected route</dt><dd>{}</dd><dt>Endpoint</dt><dd>{}</dd></dl><p>Configured, not tested. No connection or message has been sent. Save explicitly clears the previous reviewed history preference. Review the conversation default and timing preferences again where required, then restart the local Nero server. Other providers are preserved.</p><form method="post" action="/native/settings/model/save"><input type="hidden" name="model_save_token" value="{}"><button type="submit">Save reviewed configured model</button></form><p><a href="/native/settings/providers">Cancel</a></p></section>"#,
            escape(reviewed.model()),
            escape(&reviewed.route()),
            escape(&reviewed.endpoint()),
            escape(&id)
        );
        flow.pending = Some(Pending {
            id: id.clone(),
            expires: pending.expires.min(reviewed.expires()),
            scope: pending.scope,
            phase: Phase::Save(reviewed),
            selected: None,
        });
        drop(flow);
        let response = frame(&state, &out);
        let Ok(mut flow) = state.native_model_setup.lock() else {
            return conflict();
        };
        if !flow.accepts(&id,&state,true)||!flow.pending.as_ref().is_some_and(|p|matches!(&p.phase,Phase::Save(r) if r.configured_route()&&r.still_current(&state.nero_home))){
            if flow.pending.as_ref().is_some_and(|p|p.id==id){flow.pending=None;}
            return conflict();
        }
        return response;
    }
    let change = match (provider_action.as_str(), port, model, new_model) {
        ("add_provider", Some(port), Some(model), None) => ProviderChange::AddProvider {
            id: format!("nero-managed-local-{provider_id}"),
            port,
            model,
        },
        ("edit_endpoint", Some(port), None, None) => ProviderChange::EditEndpoint {
            id: provider_id,
            port,
        },
        ("add_model", None, Some(model), None) => ProviderChange::AddModel {
            id: provider_id,
            model,
        },
        ("rename_model", None, Some(old), Some(new)) => ProviderChange::RenameModel {
            id: provider_id,
            old,
            new,
        },
        ("remove_model", None, Some(model), None) => ProviderChange::RemoveModel {
            id: provider_id,
            model,
        },
        ("remove_provider", None, None, None) => ProviderChange::RemoveProvider { id: provider_id },
        _ => return conflict(),
    };
    let reviewed = match provider_model_setup::review(&state.nero_home, selection, change) {
        Ok(r) => r,
        Err(e) => return provider_error(e),
    };
    if pending.expires <= Instant::now()
        || !reviewed.still_current(&state.nero_home)
        || Scope::current(&state).is_none_or(|s| s != pending.scope)
    {
        return conflict();
    }
    let Some((before, after)) = reviewed.before_after(&state.nero_home) else {
        return conflict();
    };
    let mut out = String::from(
        r#"<section class="card model-setup-card"><h2>Review exact provider change</h2><p>Configured local metadata only. No credentials, connection, model discovery, model selection or message send. The selected route and unrelated settings are preserved. Removed managed models cannot be silently reused; provider deletion does not delete any account or key. Save only if you approve this before/after change. Restart the local Nero server before sending.</p><h3>Before</h3>"#,
    );
    render_rows(&mut out, before);
    out.push_str("<h3>After</h3>");
    render_rows(&mut out, after);
    let _ = write!(
        out,
        r#"<form method="post" action="/native/settings/providers/save"><input type="hidden" name="provider_save_token" value="{}"><button type="submit">Save reviewed provider change</button></form><p><a href="/native/settings/providers">Cancel</a></p></section>"#,
        escape(&id)
    );
    flow.pending = Some(Pending {
        id: id.clone(),
        expires: pending.expires,
        scope: pending.scope,
        phase: Phase::ProviderSave(reviewed),
        selected: None,
    });
    drop(flow);
    let response = frame(&state, &out);
    current_after_frame(&state, &id, true, response)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ProviderSaveForm {
    provider_save_token: String,
}
pub(super) async fn save(
    State(state): State<HttpServerState>,
    Form(form): Form<ProviderSaveForm>,
) -> Response {
    if !available(&state) {
        return absent();
    }
    if !token_ok(&form.provider_save_token) {
        return conflict();
    }
    let _admission = match crate::native_mode_admission::lock(&state) {
        Ok(g) => g,
        Err(r) => return r,
    };
    if !crate::native_mode_admission::utc_idle(&state)
        || !crate::native_reviewed_agent_web::ordinary_allowed(&state)
        || !crate::native_reviewed_agent_web::no_pending_memory_receipt(&state)
    {
        return conflict();
    }
    let Ok(mut flow) = state.native_model_setup.lock() else {
        return conflict();
    };
    if !accepts(&flow, &form.provider_save_token, &state, true) {
        return conflict();
    }
    let Some(pending) = flow.pending.take() else {
        return conflict();
    };
    let Phase::ProviderSave(reviewed) = pending.phase else {
        return conflict();
    };
    // Same cross-process claim exclusion as model save. No DB or model
    // mutation and no inference while holding the short writer reservation.
    let Ok((mut conn, identity)) = open_existing_http_db(&state.nero_home, true) else {
        return conflict();
    };
    if identity != pending.scope.db {
        return conflict();
    }
    let Ok(tx) = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate) else {
        return conflict();
    };
    let idle=match tx.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='nero_native_turn_claims')",[],|r|r.get::<_,bool>(0)){
        Ok(false)=>true,Ok(true)=>matches!(tx.query_row("SELECT EXISTS(SELECT 1 FROM nero_native_turn_claims WHERE expires_at>?1)",[chrono::Utc::now().timestamp()],|r|r.get::<_,bool>(0)),Ok(false)),Err(_)=>false};
    if !idle || !crate::native_mode_admission::non_skill_dispatch_idle(&state) {
        return conflict();
    }
    let current = || {
        pending.expires > Instant::now()
            && Scope::current(&state).is_some_and(|s| s == pending.scope)
            && !state.native_skill_receipts.blocked()
            && crate::native_mode_admission::non_skill_dispatch_idle(&state)
    };
    if !current() || !reviewed.still_current(&state.nero_home) {
        return conflict();
    }
    state
        .model_restart_latch
        .store(true, std::sync::atomic::Ordering::Release);
    let result = provider_model_setup::save_if(&state.nero_home, reviewed, current);
    drop(tx);
    drop(conn);
    drop(flow);
    state.shutdown_native_utc();
    state.native_approvals.cancel_all();
    native_web::clear_panels(&state);
    match result{
        Ok(saved) if saved.still_current(&state.nero_home)=>frame(&state,r#"<section class="card model-setup-card"><h2>Provider settings saved</h2><p>Configured, not tested. No model request has occurred. The selected model was not changed. Restart the local Nero server; refresh alone does not reload settings. Then use the existing model selector or Providers &amp; models to review another exact model.</p><p><a href="/native/settings/providers">Return to providers &amp; models</a></p></section>"#),
        _=>(StatusCode::CONFLICT,"Provider change did not complete normally. Inspect settings and restart before another send; no model request was made by setup.").into_response(),
    }
}
