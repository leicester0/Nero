use futures::StreamExt;
use nero_agent::agent_builder::build_provider;
use nero_config::GatewayConfig;
use nero_core::LlmProvider;

#[tokio::test]
async fn retired_provider_name_refused_even_without_credentials() {
    let p = build_provider(&GatewayConfig::default(), "nous:fixture-model");
    let result = p.chat_completion(&[], &[], None, None, None, None).await;
    assert!(result.unwrap_err().to_string().contains("retired"));
    let result = p.chat_completion_stream(&[], &[], None, None, None, None).next().await.unwrap();
    assert!(result.unwrap_err().to_string().contains("retired"));
}

#[tokio::test]
async fn generic_provider_rejects_retired_endpoint_before_request() {
    let p = nero_agent::provider::GenericProvider::new(
        "https://inference-api.nousresearch.com/v1",
        "synthetic-not-a-credential",
        "fixture-model",
    );
    let result = p.chat_completion(&[], &[], None, None, None, None).await;
    assert!(result.unwrap_err().to_string().contains("retired"));
    let result = p.chat_completion_stream(&[], &[], None, None, None, None).next().await.unwrap();
    assert!(result.unwrap_err().to_string().contains("retired"));
}
