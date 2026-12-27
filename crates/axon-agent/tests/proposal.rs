use axon_agent::{
    context::{ContextBundle, ReviewPlan, Selection, Target},
    patch::{PatchError, MAX_PATCH_BYTES},
    proposal::{PatchProposal, ProposalError},
};
use axon_core::{Command, DocumentId, Editor, HistoryLimits};
use serde_json::json;

const SOURCE: &str = "PRIVATE_PREFIX|界\r\n🦀|PRIVATE_SUFFIX";
const PATH: &str = "fixture.txt";
fn fixture() -> (Editor, DocumentId, ContextBundle) {
    let mut editor = Editor::new();
    let id = editor.open_document(SOURCE.into(), HistoryLimits::default());
    let bundle = context(&editor, id, "Change selected");
    (editor, id, bundle)
}
fn context(editor: &Editor, id: DocumentId, prompt: &str) -> ContextBundle {
    let target = Target::new("offline-preview", 1, 1, "fixture", 1).unwrap();
    let selections = [Selection {
        document: editor.document(id).unwrap(),
        logical_path: PATH,
        range: 15..24,
    }];
    let plan = ReviewPlan::prepare(target.clone(), prompt, &selections).unwrap();
    let digest = plan.digest();
    plan.approve(digest)
        .unwrap()
        .release(&target, prompt, &selections)
        .unwrap()
}
fn wire(edits: serde_json::Value) -> serde_json::Value {
    json!({"kind":"axon.patch.v1","path":PATH,"revision":0,"edits":edits})
}
fn valid() -> String {
    wire(json!([{"startByte":15,"endByte":18,"replacement":"中"}])).to_string()
}
#[test]
fn proposal_is_only_a_candidate_then_exact_one_group_undo() {
    let (mut editor, id, bundle) = fixture();
    let view = editor.open_view(id).unwrap();
    let proposal = PatchProposal::parse(&valid(), &bundle).unwrap();
    let plan = proposal.stage(&bundle, &editor, id, PATH).unwrap();
    assert_eq!(plan.before(), "界\r\n🦀");
    assert_eq!(plan.after(), "中\r\n🦀");
    assert_eq!(editor.document(id).unwrap().text(), SOURCE);
    let digest = plan.digest();
    plan.approve(digest)
        .unwrap()
        .apply(&mut editor, bundle.target(), bundle.prompt(), PATH)
        .unwrap();
    assert_eq!(
        editor.document(id).unwrap().text(),
        "PRIVATE_PREFIX|中\r\n🦀|PRIVATE_SUFFIX"
    );
    assert_eq!(editor.document(id).unwrap().history_stats().undo_groups, 1);
    editor.dispatch(view, Command::Undo).unwrap();
    assert_eq!(editor.document(id).unwrap().text(), SOURCE);
}
#[test]
fn strict_envelope_and_context_boundaries() {
    let (_, _, bundle) = fixture();
    let mut kind: serde_json::Value = serde_json::from_str(&valid()).unwrap();
    kind["kind"] = json!("shell");
    let mut extra: serde_json::Value = serde_json::from_str(&valid()).unwrap();
    extra["command"] = json!("not permitted");
    let mut stale: serde_json::Value = serde_json::from_str(&valid()).unwrap();
    stale["revision"] = json!(1);
    let mut outside: serde_json::Value = serde_json::from_str(&valid()).unwrap();
    outside["path"] = json!("other.txt");
    for (raw, error) in [
        (kind.to_string(), ProposalError::Malformed),
        (extra.to_string(), ProposalError::Malformed),
        (format!("```json\n{}\n```",valid()),ProposalError::Malformed),
        (format!("{} trailing words",valid()),ProposalError::Malformed),
        (valid().replacen("\"revision\":0","\"revision\":0,\"revision\":0",1),ProposalError::Malformed),
        (stale.to_string(),ProposalError::Stale),
        (outside.to_string(),ProposalError::OutsideContext),
        (wire(json!([{"startByte":14,"endByte":18,"replacement":"x"}])).to_string(),ProposalError::OutsideContext),
        (wire(json!([{"startByte":15,"endByte":25,"replacement":"x"}])).to_string(),ProposalError::OutsideContext),
        (wire(json!([{"startByte":16,"endByte":18,"replacement":"x"}])).to_string(),ProposalError::InvalidRange),
        (wire(json!([{"startByte":18,"endByte":19,"replacement":"x"}])).to_string(),ProposalError::InvalidRange),
        (wire(json!([{"startByte":18,"endByte":15,"replacement":"x"}])).to_string(),ProposalError::InvalidRange),
        (wire(json!([{"startByte":15,"endByte":18,"replacement":"\u{0}"}])).to_string(),ProposalError::InvalidRange),
        (wire(json!([{"startByte":15,"endByte":20,"replacement":"x"},{"startByte":18,"endByte":24,"replacement":"y"}])).to_string(),ProposalError::Overlap),
        (wire(json!([])).to_string(),ProposalError::Limit),
        (" ".repeat(MAX_PATCH_BYTES+1),ProposalError::Limit),
    ] {
        assert_eq!(PatchProposal::parse(&raw,&bundle).err(),Some(error),"{raw:.150}");
    }
}
#[test]
fn stage_revalidates_exact_context_document_path_and_revision() {
    let (mut editor, id, bundle) = fixture();
    let other = editor.open_document(SOURCE.into(), HistoryLimits::default());
    let other_bundle = context(&editor, id, "Different prompt");
    for (current, path, ctx) in [
        (id, "wrong.txt", &bundle),
        (other, PATH, &bundle),
        (id, PATH, &other_bundle),
    ] {
        assert_eq!(
            PatchProposal::parse(&valid(), &bundle)
                .unwrap()
                .stage(ctx, &editor, current, path)
                .err(),
            Some(ProposalError::Stale)
        );
    }
    assert_eq!(
        PatchProposal::parse(&valid().replace("中", "界"), &bundle)
            .unwrap()
            .stage(&bundle, &editor, id, PATH)
            .err(),
        Some(ProposalError::Stage(PatchError::NoChange))
    );
    let view = editor.open_view(id).unwrap();
    editor.dispatch(view, Command::Insert("x".into())).unwrap();
    assert!(matches!(
        PatchProposal::parse(&valid(), &bundle)
            .unwrap()
            .stage(&bundle, &editor, id, PATH),
        Err(ProposalError::Stage(_))
    ));
}
