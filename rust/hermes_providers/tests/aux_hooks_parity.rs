//! Byte-equal replay of the recorded auxiliary-hook fixtures
//! (`migration/fixtures/aux_hooks.json`, written by
//! `gen_aux_hooks_fixtures.py`). Every fact is injected: no event bus, clock,
//! env, filesystem, network or credentials are touched.

use std::fs;
use std::path::PathBuf;

use hermes_providers::aux_hooks::{
    AuxBaseFacts, AuxHookFacts, AuxHookVerdict, POST_AUXILIARY_CALL, PRE_AUXILIARY_CALL, PostFacts,
    build_base, close_loop_aux, dispatch, field, first_choice_message, loop_aux_decision,
    main_loop_api_request_allowed, post_decision, post_payload, pre_decision, pre_metrics,
    start_decision, system_prompt,
};
use serde_json::Value;

fn fixtures() -> Value {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../migration/fixtures/aux_hooks.json");
    let text = fs::read_to_string(path)
        .expect("fixture exists; regenerate with gen_aux_hooks_fixtures.py");
    serde_json::from_str(&text).expect("JSON")
}

const VERDICTS: [AuxHookVerdict; 6] = [
    AuxHookVerdict::Suppress,
    AuxHookVerdict::EmitPre,
    AuxHookVerdict::EmitPost,
    AuxHookVerdict::EmitPreAndPost,
    AuxHookVerdict::LoopAuxSuppressMain,
    AuxHookVerdict::MainLoop,
];

fn verdict(value: &Value) -> AuxHookVerdict {
    let raw = value.as_str().expect("verdict string");
    VERDICTS
        .into_iter()
        .find(|candidate| candidate.as_str() == raw)
        .expect("known verdict")
}

fn fired_names(value: &Value) -> Vec<&str> {
    value
        .as_array()
        .expect("fired array")
        .iter()
        .map(|entry| entry.as_str().expect("event string"))
        .collect()
}

fn messages_of(kwargs: &Value) -> Vec<Value> {
    for key in ["messages", "input"] {
        if let Some(items) = kwargs.get(key).and_then(Value::as_array) {
            if !items.is_empty() {
                return items.clone();
            }
        }
    }
    Vec::new()
}

#[test]
fn start_decision_parity() {
    for case in fixtures()["start_decision"].as_array().expect("array") {
        let facts = AuxHookFacts {
            pre_subscriber: case["facts"]["pre_subscriber"].as_bool().expect("bool"),
            post_subscriber: case["facts"]["post_subscriber"].as_bool().expect("bool"),
        };
        let got = start_decision(&facts);
        let expected = &case["expected"];
        let context = format!("case={case}");
        assert_eq!(
            got.as_str(),
            expected["verdict"].as_str().expect("str"),
            "{context}"
        );
        assert_eq!(
            got != AuxHookVerdict::Suppress,
            expected["handle"].as_bool().expect("bool"),
            "{context}"
        );
        let actual: Vec<&str> = match got {
            AuxHookVerdict::EmitPre => vec![PRE_AUXILIARY_CALL],
            AuxHookVerdict::EmitPost => vec![POST_AUXILIARY_CALL],
            AuxHookVerdict::EmitPreAndPost | AuxHookVerdict::LoopAuxSuppressMain => {
                vec![PRE_AUXILIARY_CALL, POST_AUXILIARY_CALL]
            }
            _ => Vec::new(),
        };
        assert_eq!(actual, fired_names(&expected["fired"]), "{context}");
    }
}

#[test]
fn pre_post_guard_parity() {
    for case in fixtures()["pre_decision"].as_array().expect("array") {
        let subscribed = case["facts"]["pre_subscriber"].as_bool().expect("bool");
        let got = pre_decision(subscribed);
        let context = format!("case={case}");
        assert_eq!(
            got.as_str(),
            case["expected"]["verdict"].as_str().expect("str"),
            "{context}"
        );
        let actual: Vec<&str> = if subscribed {
            vec![PRE_AUXILIARY_CALL]
        } else {
            Vec::new()
        };
        assert_eq!(actual, fired_names(&case["expected"]["fired"]), "{context}");
    }
    for case in fixtures()["post_decision"].as_array().expect("array") {
        let subscribed = case["facts"]["post_subscriber"].as_bool().expect("bool");
        let got = post_decision(subscribed);
        let context = format!("case={case}");
        assert_eq!(
            got.as_str(),
            case["expected"]["verdict"].as_str().expect("str"),
            "{context}"
        );
        let actual: Vec<&str> = if subscribed {
            vec![POST_AUXILIARY_CALL]
        } else {
            Vec::new()
        };
        assert_eq!(actual, fired_names(&case["expected"]["fired"]), "{context}");
    }
}

#[test]
fn loop_aux_suppresses_main_loop_api_request_parity() {
    for case in fixtures()["loop_aux_decision"].as_array().expect("array") {
        let present = case["facts"]["loop_aux_task_present"]
            .as_bool()
            .expect("bool");
        let got = loop_aux_decision(present);
        let expected = &case["expected"];
        let context = format!("case={case}");
        assert_eq!(
            got.as_str(),
            expected["verdict"].as_str().expect("str"),
            "{context}"
        );
        assert_eq!(
            main_loop_api_request_allowed(got),
            expected["main_loop_api_request_allowed"]
                .as_bool()
                .expect("bool"),
            "{context}"
        );
    }
    for case in fixtures()["close_loop_aux"].as_array().expect("array") {
        let open = case["facts"]["open_hooks"].as_bool().expect("bool");
        assert_eq!(
            close_loop_aux(open),
            case["expected"]["closed"].as_bool().expect("bool"),
            "case={case}"
        );
    }
}

#[test]
fn observer_only_fail_open_parity() {
    for case in fixtures()["dispatch_fail_open"].as_array().expect("array") {
        let event_verdict = verdict(&case["facts"]["verdict"]);
        let observer_raises = case["facts"]["observer_raises"].as_bool().expect("bool");
        let got = dispatch(event_verdict, observer_raises);
        let expected = &case["expected"];
        let context = format!("case={case}");
        assert_eq!(got.attempted, event_verdict.emits(), "{context}");
        assert_eq!(
            got.observer_error_logged,
            expected["warning_logged"].as_bool().expect("bool"),
            "{context}"
        );
        assert!(got.call_proceeds, "aux call must proceed: {context}");
        assert!(
            !expected["propagated"].as_bool().expect("bool"),
            "{context}"
        );
    }
}

#[test]
fn system_prompt_parity() {
    for case in fixtures()["system_prompt"].as_array().expect("array") {
        let messages: Vec<Value> = case["facts"]["messages"].as_array().expect("array").clone();
        let got = system_prompt(&messages, &case["facts"]["kwargs"]);
        assert_eq!(
            got,
            case["expected"]["value"].as_str().expect("str"),
            "case={case}"
        );
    }
}

#[test]
fn task_tag_classification_parity() {
    for case in fixtures()["base_payload"].as_array().expect("array") {
        let facts = &case["facts"];
        let base_facts = AuxBaseFacts {
            aux_task: facts["aux_task"].as_str().expect("str"),
            metadata: &facts["metadata"],
            base_url: facts["base_url"].as_str().expect("str"),
            model: facts["model"].as_str().expect("str"),
            provider: facts["provider"].as_str().expect("str"),
            api_mode: facts["api_mode"].as_str().expect("str"),
            streaming: facts["streaming"].as_bool().expect("bool"),
            kwargs: &facts["kwargs"],
        };
        let got = build_base(&base_facts);
        let expected = &case["expected"]["base"];
        let context = format!("case={case}");
        assert_eq!(
            got.aux_task,
            expected["aux_task"].as_str().expect("str"),
            "{context}"
        );
        assert_eq!(
            got.api_request_id,
            expected["api_request_id"].as_str().expect("str"),
            "{context}"
        );
        assert_eq!(
            got.retry_count,
            expected["retry_count"].as_i64().expect("int"),
            "{context}"
        );
        assert_eq!(
            got.api_call_count,
            expected["api_call_count"].as_i64().expect("int"),
            "{context}"
        );
        assert_eq!(
            got.model,
            expected["model"].as_str().expect("str"),
            "{context}"
        );
        assert_eq!(
            got.provider,
            expected["provider"].as_str().expect("str"),
            "{context}"
        );
        assert_eq!(
            got.base_url,
            expected["base_url"].as_str().expect("str"),
            "{context}"
        );
        assert_eq!(
            got.api_mode,
            expected["api_mode"].as_str().expect("str"),
            "{context}"
        );
        assert_eq!(
            got.streaming,
            expected["streaming"].as_bool().expect("bool"),
            "{context}"
        );
        assert_eq!(
            got.message_count as u64,
            expected["message_count"].as_u64().expect("uint"),
            "{context}"
        );
        match expected["plugin_id"].as_str() {
            Some(plugin_id) => assert_eq!(got.plugin_id.as_deref(), Some(plugin_id), "{context}"),
            None => assert!(got.plugin_id.is_none(), "{context}"),
        }
    }
}

#[test]
fn pre_metrics_parity() {
    for case in fixtures()["pre_metrics"].as_array().expect("array") {
        let kwargs = &case["facts"]["kwargs"];
        let messages = messages_of(kwargs);
        let got = pre_metrics(&messages, kwargs);
        let expected = &case["expected"];
        let context = format!("case={case}");
        assert_eq!(
            got.total_chars as u64,
            expected["total_chars"].as_u64().expect("uint"),
            "{context}"
        );
        assert_eq!(
            got.approx_input_tokens as u64,
            expected["approx_input_tokens"].as_u64().expect("uint"),
            "{context}"
        );
        assert_eq!(
            got.tool_count as u64,
            expected["tool_count"].as_u64().expect("uint"),
            "{context}"
        );
        assert_eq!(
            got.system_prompt,
            expected["system_prompt"].as_str().expect("str"),
            "{context}"
        );
        match expected["max_tokens"].as_i64() {
            Some(max_tokens) => assert_eq!(
                got.max_tokens.as_ref().and_then(Value::as_i64),
                Some(max_tokens),
                "{context}"
            ),
            None => assert!(got.max_tokens.is_none(), "{context}"),
        }
    }
}

#[test]
fn post_branch_parity() {
    for case in fixtures()["post_branch"].as_array().expect("array") {
        let facts = PostFacts {
            error_present: case["facts"]["error_present"].as_bool().expect("bool"),
            streaming: case["facts"]["streaming"].as_bool().expect("bool"),
            response: &case["facts"]["response"],
        };
        let got = post_payload(&facts);
        let expected = &case["expected"];
        let context = format!("case={case}");
        assert_eq!(
            got.shape.as_str(),
            expected["shape"].as_str().expect("str"),
            "{context}"
        );
        match expected["finish_reason"].as_str() {
            Some(reason) => assert_eq!(got.finish_reason.as_deref(), Some(reason), "{context}"),
            None => assert!(got.finish_reason.is_none(), "{context}"),
        }
        match expected["response_model"].as_str() {
            Some(model) => assert_eq!(got.response_model.as_deref(), Some(model), "{context}"),
            None => assert!(got.response_model.is_none(), "{context}"),
        }
        assert_eq!(
            got.assistant_content_chars as u64,
            expected["assistant_content_chars"].as_u64().expect("uint"),
            "{context}"
        );
        assert_eq!(
            got.assistant_tool_call_count as u64,
            expected["assistant_tool_call_count"]
                .as_u64()
                .expect("uint"),
            "{context}"
        );
        assert_eq!(
            got.usage_is_none,
            expected["usage_is_none"].as_bool().expect("bool"),
            "{context}"
        );
        assert_eq!(
            got.response_is_none,
            expected["response_is_none"].as_bool().expect("bool"),
            "{context}"
        );
    }
}

#[test]
fn wire_access_parity() {
    // `_field` / `_first_choice_message` are exercised through a completed
    // response; the zeroed branch never reads the response.
    for case in fixtures()["post_branch"].as_array().expect("array") {
        if case["name"].as_str() != Some("from_response") {
            continue;
        }
        let response = &case["facts"]["response"];
        let expected = &case["expected"];
        assert_eq!(
            field(response, "model").and_then(Value::as_str),
            expected["response_model"].as_str()
        );
        let (message, finish_reason) = first_choice_message(response);
        assert_eq!(
            finish_reason.and_then(Value::as_str),
            expected["finish_reason"].as_str()
        );
        let content = message
            .and_then(|entry| field(entry, "content"))
            .and_then(Value::as_str)
            .map_or(0, |text| text.chars().count());
        assert_eq!(
            content as u64,
            expected["assistant_content_chars"].as_u64().expect("uint")
        );
    }
}
