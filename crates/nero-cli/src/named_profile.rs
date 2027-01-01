//! Explicit read-only named-profile CLI subset. Dispatch before telemetry,
//! legacy handlers, environment merge, provider discovery or session creation.
use crate::cli::{Cli, CliCommand};
use nero_config::named_profile::{NamedProfile, SelectionError};
use std::path::PathBuf;

#[cfg(unix)]
fn account_root() -> Result<PathBuf, SelectionError> {
    use std::{
        ffi::{CStr, OsStr},
        os::unix::ffi::OsStrExt,
    };
    // OS account home, not ambient HOME/NERO_HOME or current directory.
    // The bounded passwd lookup is standard local account metadata; no
    // credential/config file values or user-supplied paths are consulted.
    let uid = unsafe { libc::geteuid() };
    let mut passwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut result = std::ptr::null_mut();
    let mut buffer = vec![0u8; 64 * 1024];
    let status = unsafe {
        libc::getpwuid_r(
            uid,
            &mut passwd,
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            &mut result,
        )
    };
    if status != 0 || result.is_null() || passwd.pw_dir.is_null() {
        return Err(SelectionError::Unavailable);
    }
    let path = PathBuf::from(OsStr::from_bytes(
        unsafe { CStr::from_ptr(passwd.pw_dir) }.to_bytes(),
    ));
    if !path.is_absolute() {
        return Err(SelectionError::Unavailable);
    }
    Ok(path.join(".nero"))
}
#[cfg(not(unix))]
fn account_root() -> Result<PathBuf, SelectionError> {
    Err(SelectionError::Unavailable)
}

/// Return only the requested safe scalar or selected CLI session IDs. No
/// unsupported command dispatches into the default/ambient legacy handlers.
pub fn selected_output(cli: &Cli) -> Result<String, SelectionError> {
    let name = cli.profile.as_deref().ok_or(SelectionError::InvalidName)?;
    if cli.model.is_some() || cli.personality.is_some() {
        return Err(SelectionError::Unsupported);
    }
    let command = cli.effective_command();
    // Validate action *before* looking up a profile. Unsupported operations
    // cannot accidentally read configuration or invoke a provider.
    match &command {
        CliCommand::Config { action, key, value }
            if action.as_deref() == Some("get")
                && value.is_none()
                && key
                    .as_deref()
                    .is_some_and(|k| matches!(k, "model" | "personality" | "max_turns")) => {}
        CliCommand::Model {
            provider_model,
            sub_action,
            sub_arg,
        } if provider_model.is_none() && sub_action.is_none() && sub_arg.is_none() => {}
        CliCommand::Sessions {
            action,
            id,
            name,
            output,
        } if matches!(action.as_deref(), None | Some("list"))
            && id.is_none()
            && name.is_none()
            && output.is_none() => {}
        CliCommand::Profile { action, name }
            if matches!(action.as_deref(), None | Some("current")) && name.is_none() => {}
        _ => return Err(SelectionError::Unsupported),
    }
    let root = match &cli.config_dir {
        Some(root) => PathBuf::from(root),
        None => account_root()?,
    };
    let profile = NamedProfile::select(&root, name)?;
    let output = match command {
        CliCommand::Config { key: Some(key), .. } => profile.safe_config_value(&key)?,
        CliCommand::Model { .. } => {
            format!("Current model: {}", profile.safe_config_value("model")?)
        }
        CliCommand::Sessions { .. } => {
            profile.revalidate()?;
            let ids = nero_agent::session_scope::list_selected_cli_session_ids(profile.home())
                .map_err(|_| SelectionError::Unavailable)?;
            let mut out = format!("Saved CLI sessions ({})", ids.len());
            for id in ids {
                out.push_str("\n  ");
                out.push_str(&id);
            }
            out
        }
        CliCommand::Profile { .. } => format!("Current selected profile: {}", profile.name()),
        _ => return Err(SelectionError::Unsupported),
    };
    profile.revalidate()?;
    Ok(output)
}
