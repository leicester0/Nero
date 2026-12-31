//! Backend manager – orchestrates the active terminal backend.

use std::sync::Arc;

use nero_config::{TerminalBackendType, TerminalConfig};
use nero_core::{AgentError, CommandOutput, TerminalBackend};

use crate::local::LocalBackend;

#[cfg(feature = "docker")]
use crate::docker::DockerBackend;

#[cfg(feature = "ssh")]
use crate::ssh::SshBackend;

#[cfg(feature = "daytona")]
use crate::daytona::DaytonaBackend;

#[cfg(feature = "modal")]
use crate::modal::ModalBackend;

#[cfg(feature = "singularity")]
use crate::singularity::SingularityBackend;

/// The builtin agent registry still includes host-only file patch/search,
/// code execution, and process tools. Until every tool can be scoped to a
/// verified worker, refusing a requested non-local agent backend is safer than
/// silently mixing isolated commands and host filesystem operations.
pub fn local_agent_backend(
    config: &TerminalConfig,
) -> Result<Arc<dyn TerminalBackend>, AgentError> {
    if config.backend != TerminalBackendType::Local {
        return Err(AgentError::Config(format!(
            "Isolated agent backend {:?} is not verified; refusing to use the local host",
            config.backend
        )));
    }
    Ok(Arc::new(LocalBackend::new(
        config.timeout,
        config.max_output_size,
    )))
}

/// A missing compiled backend never runs commands or file operations on host.
struct UnavailableBackend {
    requested: TerminalBackendType,
}

impl UnavailableBackend {
    fn unavailable(&self) -> AgentError {
        AgentError::Config(format!(
            "Backend {:?} is not available; refusing local fallback",
            self.requested
        ))
    }
}

#[async_trait::async_trait]
impl TerminalBackend for UnavailableBackend {
    async fn execute_command(
        &self,
        _command: &str,
        _timeout: Option<u64>,
        _workdir: Option<&str>,
        _background: bool,
        _pty: bool,
    ) -> Result<CommandOutput, AgentError> {
        Err(self.unavailable())
    }
    async fn read_file(
        &self,
        _path: &str,
        _offset: Option<u64>,
        _limit: Option<u64>,
    ) -> Result<String, AgentError> {
        Err(self.unavailable())
    }
    async fn write_file(&self, _path: &str, _content: &str) -> Result<(), AgentError> {
        Err(self.unavailable())
    }
    async fn file_exists(&self, _path: &str) -> Result<bool, AgentError> {
        Err(self.unavailable())
    }
}

/// Manages the active terminal backend and provides a unified interface
/// for command execution and file operations regardless of backend type.
pub struct BackendManager {
    current_backend: Arc<dyn TerminalBackend>,
    config: TerminalConfig,
}

impl BackendManager {
    /// Create a new `BackendManager` with the given configuration.
    ///
    /// The initial backend is selected based on `config.backend`.
    /// If the selected backend type is not available (e.g. compiled without
    /// the corresponding feature), every operation returns a configuration error.
    pub fn new(config: TerminalConfig) -> Self {
        let backend: Arc<dyn TerminalBackend> = Self::create_backend(&config);
        Self {
            current_backend: backend,
            config,
        }
    }

    /// Create the appropriate backend based on configuration.
    fn create_backend(config: &TerminalConfig) -> Arc<dyn TerminalBackend> {
        match config.backend {
            TerminalBackendType::Local => {
                Arc::new(LocalBackend::new(config.timeout, config.max_output_size))
            }
            #[cfg(feature = "docker")]
            TerminalBackendType::Docker => Arc::new(DockerBackend::new(
                None,
                None,
                config.timeout,
                config.max_output_size,
            )),
            #[cfg(feature = "ssh")]
            TerminalBackendType::Ssh => Arc::new(SshBackend::new(
                "localhost".to_string(),
                22,
                None,
                None,
                config.timeout,
                config.max_output_size,
            )),
            #[cfg(feature = "daytona")]
            TerminalBackendType::Daytona => Arc::new(DaytonaBackend::new(
                None,
                None,
                None,
                config.timeout,
                config.max_output_size,
            )),
            #[cfg(feature = "modal")]
            TerminalBackendType::Modal => Arc::new(ModalBackend::new(
                None,
                None,
                config.timeout,
                config.max_output_size,
            )),
            #[cfg(feature = "singularity")]
            TerminalBackendType::Singularity => Arc::new(SingularityBackend::new(
                None,
                None,
                config.timeout,
                config.max_output_size,
            )),
            #[allow(unreachable_patterns)]
            _ => {
                tracing::warn!(
                    "Backend type {:?} not available (feature not enabled); local fallback refused",
                    config.backend
                );
                Arc::new(UnavailableBackend {
                    requested: config.backend,
                })
            }
        }
    }

    /// Execute a command through the active backend.
    pub async fn execute_command(
        &self,
        command: &str,
        timeout: Option<u64>,
        workdir: Option<&str>,
        background: bool,
        pty: bool,
    ) -> Result<CommandOutput, AgentError> {
        self.current_backend
            .execute_command(command, timeout, workdir, background, pty)
            .await
    }

    /// Read a file through the active backend.
    pub async fn read_file(
        &self,
        path: &str,
        offset: Option<u64>,
        limit: Option<u64>,
    ) -> Result<String, AgentError> {
        self.current_backend.read_file(path, offset, limit).await
    }

    /// Write a file through the active backend.
    pub async fn write_file(&self, path: &str, content: &str) -> Result<(), AgentError> {
        self.current_backend.write_file(path, content).await
    }

    /// Check if a file exists through the active backend.
    pub async fn file_exists(&self, path: &str) -> Result<bool, AgentError> {
        self.current_backend.file_exists(path).await
    }

    /// Switch to a different backend type at runtime.
    ///
    /// Creates a new backend of the specified type and replaces the active one.
    /// If the feature for the requested backend is not compiled in, returns an error.
    pub fn switch_backend(&mut self, backend_type: TerminalBackendType) -> Result<(), AgentError> {
        // Validate that the backend type is available
        match backend_type {
            TerminalBackendType::Local => {}
            #[cfg(feature = "docker")]
            TerminalBackendType::Docker => {}
            #[cfg(feature = "ssh")]
            TerminalBackendType::Ssh => {}
            #[cfg(feature = "daytona")]
            TerminalBackendType::Daytona => {}
            #[cfg(feature = "modal")]
            TerminalBackendType::Modal => {}
            #[cfg(feature = "singularity")]
            TerminalBackendType::Singularity => {}
            #[allow(unreachable_patterns)]
            _ => {
                return Err(AgentError::Config(format!(
                    "Backend type {:?} is not available (feature not enabled at compile time)",
                    backend_type
                )));
            }
        }

        self.config.backend = backend_type;
        self.current_backend = Self::create_backend(&self.config);
        Ok(())
    }

    /// Get a reference to the current configuration.
    pub fn config(&self) -> &TerminalConfig {
        &self.config
    }

    /// Get the current backend type.
    pub fn backend_type(&self) -> TerminalBackendType {
        self.config.backend
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn agent_requires_explicit_local_until_isolation_is_verified() {
        for backend in [
            TerminalBackendType::Docker,
            TerminalBackendType::Ssh,
            TerminalBackendType::Daytona,
            TerminalBackendType::Modal,
            TerminalBackendType::Singularity,
        ] {
            let cfg = TerminalConfig {
                backend,
                ..Default::default()
            };
            assert!(
                matches!(local_agent_backend(&cfg), Err(AgentError::Config(message)) if message.contains("refusing to use the local host"))
            );
        }
        let cfg = TerminalConfig {
            backend: TerminalBackendType::Local,
            ..Default::default()
        };
        let backend = local_agent_backend(&cfg).expect("explicit local");
        let out = backend
            .execute_command("echo synthetic_fixture", Some(1), None, false, false)
            .await
            .unwrap();
        assert_eq!(out.stdout.trim(), "synthetic_fixture");
    }

    #[tokio::test]
    #[cfg(not(feature = "docker"))]
    async fn uncompiled_docker_backend_refuses_all_operations_without_host_side_effects() {
        let cfg = TerminalConfig {
            backend: TerminalBackendType::Docker,
            ..Default::default()
        };
        let manager = BackendManager::new(cfg);
        let tmp = tempfile::tempdir().unwrap();
        let marker = tmp.path().join("must_not_be_created");
        let path = marker.to_str().unwrap();
        assert!(matches!(
            manager
                .execute_command("echo synthetic_fixture", None, None, false, false)
                .await,
            Err(AgentError::Config(_))
        ));
        assert!(matches!(
            manager.read_file(path, None, None).await,
            Err(AgentError::Config(_))
        ));
        assert!(matches!(
            manager.write_file(path, "synthetic").await,
            Err(AgentError::Config(_))
        ));
        assert!(matches!(
            manager.file_exists(path).await,
            Err(AgentError::Config(_))
        ));
        assert!(!marker.exists());
        assert_eq!(manager.backend_type(), TerminalBackendType::Docker);
    }
}
