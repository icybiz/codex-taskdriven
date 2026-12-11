use super::*;
use codex_protocol::config_types::ModelRouting;
use pretty_assertions::assert_eq;

async fn next_settings_with_routing(
    app_server: &mut AppServerSession,
    thread_id: ThreadId,
    expected: ModelRouting,
) -> ThreadSettingsUpdatedNotification {
    for _ in 0..4 {
        let notification = next_thread_settings_updated(app_server, thread_id).await;
        if notification
            .thread_settings
            .collaboration_mode
            .settings
            .model_routing
            == expected
        {
            return notification;
        }
    }
    panic!("expected {expected:?} thread settings for {thread_id}");
}

#[tokio::test]
async fn taskdriven_selection_uses_catalog_without_changing_shared_default_and_can_be_disabled()
-> Result<()> {
    Box::pin(async {
        let mut app = make_test_app().await;
        for feature in [Feature::StepModelSwitching, Feature::AutonomousWorkPhase] {
            app.config.features.enable(feature)?;
            app.chat_widget
                .set_feature_enabled(feature, /*enabled*/ true);
        }
        let mut app_server = crate::start_embedded_app_server_for_picker(&app.config).await?;
        let started = app_server.start_thread(&app.config).await?;
        let thread_id = started.session.thread_id;
        app.enqueue_primary_thread_session(started.session, started.turns)
            .await?;
        let expected = app
            .chat_widget
            .set_taskdriven_enabled(true)
            .map_err(anyhow::Error::msg)?;
        let expected_model = expected.model().to_string();
        let expected_effort = expected.reasoning_effort();
        let config_path = app.config.codex_home.join("config.toml");
        let original_config = std::fs::read(&config_path).ok();
        let mut tui = crate::tui::test_support::make_test_tui()?;
        app.handle_event(&mut tui, &mut app_server, AppEvent::SelectTaskDriven)
            .await?;
        let updated =
            next_settings_with_routing(&mut app_server, thread_id, ModelRouting::TaskDriven).await;
        assert_eq!(
            (
                updated.thread_settings.model,
                updated.thread_settings.effort,
                updated
                    .thread_settings
                    .collaboration_mode
                    .settings
                    .model_routing
            ),
            (
                expected_model.clone(),
                expected_effort.clone(),
                ModelRouting::TaskDriven
            ),
        );
        assert!(app.chat_widget.taskdriven_selected());
        assert_eq!(std::fs::read(&config_path).ok(), original_config);

        // Selecting that same concrete model must still exit automatic routing.
        app.handle_event(
            &mut tui,
            &mut app_server,
            AppEvent::UpdateModel(expected_model.clone()),
        )
        .await?;
        let updated =
            next_settings_with_routing(&mut app_server, thread_id, ModelRouting::Fixed).await;
        assert_eq!(
            updated
                .thread_settings
                .collaboration_mode
                .settings
                .model_routing,
            ModelRouting::Fixed
        );
        assert!(!app.chat_widget.taskdriven_selected());
        app.handle_event(
            &mut tui,
            &mut app_server,
            AppEvent::PersistModelSelection {
                model: expected_model,
                effort: expected_effort,
            },
        )
        .await?;
        let persisted: toml::Value = toml::from_str(&std::fs::read_to_string(config_path)?)?;
        assert_eq!(persisted["model_routing"].as_str(), Some("fixed"));
        app_server.shutdown().await?;
        Ok(())
    })
    .await
}
