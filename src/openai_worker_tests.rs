#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn openai_workers_use_their_own_route_and_only_api_workers_need_approval() {
    use arko_ai::OpenAIRoute::{ApiKey, ChatGpt};
    for default in [ChatGpt, ApiKey] {
        let temp = tempfile::tempdir().unwrap();
        let plan: Seen = Arc::default();
        let api: Seen = Arc::default();
        let answer = |_: &str, _: &str| complete("w", "Checked.");
        let login = worker_server(plan.clone(), answer).await;
        let key = worker_server(api.clone(), answer).await;
        let client = login.both_routes(&key, default);
        let (mut h, mut inputs, input) = harness(temp.path(), client, true);
        h.model_command("sol");
        h.settings.worker_billing = crate::billing::WorkerBilling::Ask;
        h.start_new_workers();
        let feed = h.feed.clone();
        let sender = input.clone();
        let approvals = tokio::spawn(async move {
            for _ in 0..if default == ChatGpt { 1 } else { 2 } {
                until(|| !feed.approvals().is_empty()).await;
                let pending = feed.approvals();
                assert_eq!(pending.len(), 1);
                assert!(pending[0].approval.title().contains("billed per token"));
                send_tray_answer(&sender, &pending, &[0], true, "");
                until_answered(&feed, &pending).await;
            }
        });
        let (first, other, main) = if default == ChatGpt {
            ("Start on openai:sol.", &api, &plan)
        } else {
            ("Start on chatgpt:sol.", &plan, &api)
        };
        start_worker(&mut h, &mut inputs, first).await;
        assert_eq!(worker_with(other, first).unwrap().0, "gpt-6.2-sol");
        assert!(
            main.lock()
                .unwrap()
                .iter()
                .all(|(who, model, ..)| who == "main" && model == "gpt-6.2-sol")
        );
        for message in [
            "Start on sol.",
            "Start on openai:sol.",
            "Start on chatgpt:sol.",
        ] {
            start_worker(&mut h, &mut inputs, message).await;
        }
        approvals.await.unwrap();
        assert!(worker_with(main, "Start on sol.").is_some());
        assert!(worker_with(&plan, "Start on chatgpt:sol.").is_some());
        assert!(worker_with(&api, "Start on openai:sol.").is_some());
        assert!(other.lock().unwrap().iter().all(|(who, ..)| who != "main"));
        let allowed: Vec<String> =
            serde_json::from_slice(&std::fs::read(h.session.dir.join("api-models.json")).unwrap())
                .unwrap();
        assert!(allowed.iter().any(|name| name == "openai:gpt-6.2-sol"));
        assert_eq!(
            allowed.iter().any(|name| name == "gpt-6.2-sol"),
            default == ApiKey
        );
        h.settings.worker_billing = crate::billing::WorkerBilling::Plans;
        h.start_new_workers();
        let workers = || {
            api.lock()
                .unwrap()
                .iter()
                .filter(|(who, ..)| who != "main")
                .count()
        };
        let before = workers();
        start_worker(&mut h, &mut inputs, "Start on openai:sol.").await;
        assert_eq!(workers(), before);
        let refusal = last_result(main);
        assert!(refusal.contains("/worker-billing plans"), "{refusal}");
        if default == ChatGpt {
            assert!(refusal.contains("sol"), "{refusal}");
        }
        let report = h.details.cost();
        assert_eq!(report.worker_parts.len(), 2);
        let plan = &report.worker_parts[0];
        let api = &report.worker_parts[1];
        assert_eq!(plan.plan, Some("ChatGPT plan"));
        assert_eq!(plan.billed, 0.0);
        assert!(plan.api > 0.0);
        assert_eq!(api.plan, None);
        assert!(api.billed > 0.0);
        assert_eq!(report.workers.billed, api.billed);
        assert_eq!(report.workers.input, plan.input + api.input);
        let lines = providers::cost_lines(&report.main_parts, &report.worker_parts, &report.plans);
        assert!(
            lines.iter().any(
                |line| line.text.starts_with("workers ≈") && line.text.contains("ChatGPT plan")
            )
        );
        assert!(lines.iter().any(
            |line| line.text.starts_with("workers $") && line.text.contains("billed per token")
        ));
        login.assert_separate_credentials(&key);
        h.crew.as_ref().unwrap().shutdown().await;
    }
}
