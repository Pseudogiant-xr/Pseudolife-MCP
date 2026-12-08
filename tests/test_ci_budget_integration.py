"""The batch may derive CI identities only after member reasons are verified."""
import copy
import json
from pathlib import Path
from types import SimpleNamespace

import pytest
import yaml

from ops import integrate as batch
from rust.ci import ci_budget


def setup_reader(monkeypatch, tmp_path, *, legacy=False):
    before = {"jobs": {"test": {"runs-on": "ubuntu-latest", "steps": [{"run": "echo before"}]}}}
    current = copy.deepcopy(before)
    current["jobs"]["test"]["steps"][0]["run"] = "echo after"
    old = ci_budget.definition_fingerprints("ci.yml", before)
    new = ci_budget.definition_fingerprints("ci.yml", current)
    budget = {"ci.yml": {"jobs": {"test": {"minutes": 1.0}}, "measured_on": [1, 2]}}
    baseline = json.dumps({"schema": 1, "workflows": {"ci.yml": old}})
    data = {
        ("base", batch.CI_FINGERPRINTS): baseline,
        ("common", batch.CI_FINGERPRINTS): baseline,
        ("member", batch.CI_FINGERPRINTS): None if legacy else baseline,
        ("base", ".github/workflows/ci.yml"): yaml.safe_dump(before),
        ("common", ".github/workflows/ci.yml"): yaml.safe_dump(before),
        ("member", ".github/workflows/ci.yml"): yaml.safe_dump(current),
        ("common", batch.CI_BUDGET): json.dumps(budget),
        ("member", batch.CI_BUDGET): json.dumps(budget),
    }
    if legacy:
        previous, present = copy.deepcopy(budget), copy.deepcopy(budget)
        previous["ci.yml"]["fingerprints"] = old
        present["ci.yml"]["fingerprints"] = new
        present["ci.yml"]["accepted"] = [{"job": "test", "fingerprint": new["test"], "reason": "prints one line"}]
        # Legacy reasons are judged only on a base from before generated
        # baselines; on a later base the branch must merge it first.
        data[("base", batch.CI_FINGERPRINTS)] = None
        data[("common", batch.CI_FINGERPRINTS)] = None
        data[("common", batch.CI_BUDGET)] = json.dumps(previous)
        data[("member", batch.CI_BUDGET)] = json.dumps(present)
    records = []
    monkeypatch.setattr(batch, "_budget_tools", lambda _: (ci_budget, None, None))
    monkeypatch.setattr(batch, "_budget_text", lambda rev, path: data.get((rev, path)))
    monkeypatch.setattr(batch, "_out", lambda *args: "common" if args[0] == "merge-base" else str(tmp_path.resolve()))
    monkeypatch.setattr(batch, "_budget_records", lambda rev, module: records)
    return data, records, old, new


def test_generated_identity_cannot_replace_a_member_cost_reason(monkeypatch, tmp_path):
    _, records, old, new = setup_reader(monkeypatch, tmp_path)
    member = SimpleNamespace(sha="member")
    with pytest.raises(ValueError, match="without a reviewed cost reason"):
        batch._budget_member_evidence("base", member)
    records.append({"schema": 1, "workflow": "ci.yml", "job": "test", "before": old["test"],
                    "fingerprint": new["test"], "reason": "prints one line"})
    assert batch._budget_member_evidence("base", member) == []


def test_a_member_cannot_regenerate_its_own_baseline(monkeypatch, tmp_path):
    data, _, _, new = setup_reader(monkeypatch, tmp_path)
    data[("member", batch.CI_FINGERPRINTS)] = json.dumps({"schema": 1, "workflows": {"ci.yml": new}})
    with pytest.raises(ValueError, match="PR changed generated fingerprints"):
        batch._budget_member_evidence("base", SimpleNamespace(sha="member"))


def test_legacy_member_reason_is_preserved_as_audit_data(monkeypatch, tmp_path):
    _, _, _, new = setup_reader(monkeypatch, tmp_path, legacy=True)
    imported = batch._budget_member_evidence("base", SimpleNamespace(sha="member"))
    assert imported == [{"workflow": "ci.yml", "job": "test", "fingerprint": new["test"], "reason": "prints one line"}]


def test_unverified_legacy_fingerprint_is_not_imported(monkeypatch, tmp_path):
    data, _, _, _ = setup_reader(monkeypatch, tmp_path, legacy=True)
    value = json.loads(data[("member", batch.CI_BUDGET)])
    value["ci.yml"]["fingerprints"]["test"] = "a" * 16
    data[("member", batch.CI_BUDGET)] = json.dumps(value)
    with pytest.raises(ValueError, match="unverified legacy cost data"):
        batch._budget_member_evidence("base", SimpleNamespace(sha="member"))


def test_member_scope_source_is_hashed_without_being_executed(monkeypatch, tmp_path):
    data, records, _, _ = setup_reader(monkeypatch, tmp_path)
    marker = tmp_path / "member-executed"
    before = {"jobs": {"test": {"runs-on": "ubuntu-latest", "strategy": {"matrix": {
        "suite": "${{ fromJSON(needs.scope.outputs.parity).suite }}"}}}}}
    source = f"from pathlib import Path\nPath({str(marker)!r}).touch()\n"
    old = ci_budget.definition_fingerprints("rust.yml", before, "original source")
    new = ci_budget.definition_fingerprints("rust.yml", before, source)
    baseline = json.dumps({"schema": 1, "workflows": {"rust.yml": old}})
    for rev in ("base", "common", "member"):
        data[(rev, batch.CI_FINGERPRINTS)] = baseline
    for rev in ("common", "member"):
        data[(rev, batch.CI_BUDGET)] = json.dumps({"rust.yml": {"jobs": {}}})
    for rev in ("base", "common", "member"):
        data[(rev, ".github/workflows/rust.yml")] = yaml.safe_dump(before)
    data[("base", batch.CI_SCOPE_CODE)] = "original source"
    data[("common", batch.CI_SCOPE_CODE)] = "original source"
    data[("member", batch.CI_SCOPE_CODE)] = source
    records.append({"workflow": "rust.yml", "job": "test", "before": old["test"],
                    "fingerprint": new["test"], "reason": "metadata reader fixture"})
    assert batch._budget_member_evidence("base", SimpleNamespace(sha="member")) == []
    assert not marker.exists()


def test_redirected_generated_paths_are_refused_without_writes(monkeypatch, tmp_path):
    root = tmp_path.resolve()
    target, outside = root / batch.CI_FINGERPRINTS, root.parent / "outside.json"
    resolve = Path.resolve
    monkeypatch.setattr(Path, "resolve", lambda path, *args, **kwargs: outside if path == target else resolve(path, *args, **kwargs))
    with pytest.raises(batch.Refusal, match="redirected"):
        batch._metadata_target(root, batch.CI_FINGERPRINTS)
    assert not outside.exists()


def test_regular_generated_paths_remain_valid(tmp_path):
    root = tmp_path.resolve()
    assert batch._metadata_target(root, batch.CI_FINGERPRINTS) == root / batch.CI_FINGERPRINTS


def test_unresolvable_generated_path_is_refused(monkeypatch, tmp_path):
    root = tmp_path.resolve()
    monkeypatch.setattr(Path, "resolve", lambda path: (_ for _ in ()).throw(RuntimeError("symlink loop")))
    with pytest.raises(batch.Refusal, match="cannot be resolved"):
        batch._metadata_target(root, batch.CI_FINGERPRINTS)


def test_regeneration_preserves_numeric_data_and_legacy_reasons(monkeypatch, tmp_path):
    data, records, old, new = setup_reader(monkeypatch, tmp_path)
    records.append({"workflow": "ci.yml", "job": "test", "before": old["test"],
                    "fingerprint": new["test"], "reason": "prints one line"})
    data[("HEAD", batch.CI_BUDGET)] = data[("member", batch.CI_BUDGET)]
    data[("HEAD", ".github/workflows/ci.yml")] = data[("member", ".github/workflows/ci.yml")]
    target = tmp_path / batch.CI_BUDGET
    target.parent.mkdir(parents=True)
    target.write_text(data[("HEAD", batch.CI_BUDGET)])
    original = target.read_bytes()
    reason = {"workflow": "ci.yml", "job": "test", "fingerprint": new["test"], "reason": "prints one line"}
    monkeypatch.setattr(batch, "_budget_member_evidence", lambda base, member: [reason])
    staged = []
    monkeypatch.setattr(batch, "git", lambda *args, **kwargs: staged.append(args))
    plan = SimpleNamespace(base_sha="base", merged=[SimpleNamespace(sha="member")])
    paths = batch._regenerate_budget(plan, tmp_path.resolve())
    assert paths == {batch.CI_FINGERPRINTS, f"{batch.CI_ACCEPT}/imported-member.json"}
    assert target.read_bytes() == original
    baseline = json.loads((tmp_path / batch.CI_FINGERPRINTS).read_text())
    assert baseline["workflows"]["ci.yml"] == new
    archive = json.loads((tmp_path / batch.CI_ACCEPT / "imported-member.json").read_text())
    assert archive["legacy"] is True and archive["accepted"] == [reason]
    assert all(command[0] == "add" for command in staged)


def test_budget_loader_reads_only_master_code(monkeypatch):
    source = Path(ci_budget.__file__).read_text(encoding="utf-8")
    requested = []
    def read(rev, path):
        requested.append((rev, path))
        return source if rev == "base" and path == batch.CI_BUDGET_CODE else None
    monkeypatch.setattr(batch, "_budget_text", read)
    module, resolver, scope = batch._budget_tools.__wrapped__("base")
    assert module.definition_fingerprints("ci.yml", {"jobs": {}}) == {}
    assert resolver is None and scope is None
    assert all(rev == "base" for rev, _ in requested)


def test_cleanly_merged_legacy_fields_are_normalized_without_changing_prices(monkeypatch, tmp_path):
    data, records, old, new = setup_reader(monkeypatch, tmp_path)
    records.append({"workflow": "ci.yml", "job": "test", "before": old["test"],
                    "fingerprint": new["test"], "reason": "prints one line"})
    legacy = json.loads(data[("member", batch.CI_BUDGET)])
    legacy["ci.yml"].update({"fingerprints": {"test": "a" * 16}, "accepted": []})
    data[("HEAD", batch.CI_BUDGET)] = json.dumps(legacy)
    data[("HEAD", ".github/workflows/ci.yml")] = data[("member", ".github/workflows/ci.yml")]
    monkeypatch.setattr(batch, "_budget_member_evidence", lambda base, member: [])
    monkeypatch.setattr(batch, "git", lambda *args, **kwargs: None)
    plan = SimpleNamespace(base_sha="base", merged=[])
    paths = batch._regenerate_budget(plan, tmp_path.resolve())
    assert batch.CI_BUDGET in paths
    result = json.loads((tmp_path / batch.CI_BUDGET).read_text())
    assert result == ci_budget.budget_data(legacy)


def test_fragment_cannot_approve_a_different_baseline(monkeypatch, tmp_path):
    _, records, _, new = setup_reader(monkeypatch, tmp_path)
    records.append({"workflow": "ci.yml", "job": "test", "before": "f" * 16,
                    "fingerprint": new["test"], "reason": "wrong starting definition"})
    with pytest.raises(ValueError, match="without a reviewed cost reason"):
        batch._budget_member_evidence("base", SimpleNamespace(sha="member"))


@pytest.mark.parametrize("fragment", [False, True])
def test_new_format_member_cannot_reintroduce_legacy_approvals(monkeypatch, tmp_path, fragment):
    data, records, _, new = setup_reader(monkeypatch, tmp_path)
    value = json.loads(data[("member", batch.CI_BUDGET)])
    claimed = "a" * 16 if fragment else new["test"]
    value["ci.yml"]["fingerprints"] = {"test": claimed}
    if fragment:
        records.append({"workflow": "ci.yml", "job": "test", "before": claimed,
                        "fingerprint": new["test"], "reason": "forged baseline"})
    else:
        value["ci.yml"]["accepted"] = [{"job": "test", "fingerprint": claimed, "reason": "old approval route"}]
    data[("member", batch.CI_BUDGET)] = json.dumps(value)
    with pytest.raises(ValueError, match="reintroduced legacy"):
        batch._budget_member_evidence("base", SimpleNamespace(sha="member"))


def test_legacy_fragment_cannot_choose_its_own_before_fingerprint(monkeypatch, tmp_path):
    data, records, _, new = setup_reader(monkeypatch, tmp_path, legacy=True)
    value = json.loads(data[("member", batch.CI_BUDGET)])
    value["ci.yml"]["fingerprints"]["test"] = "a" * 16
    value["ci.yml"]["accepted"] = []
    data[("member", batch.CI_BUDGET)] = json.dumps(value)
    records.append({"workflow": "ci.yml", "job": "test", "before": "a" * 16,
                    "fingerprint": new["test"], "reason": "forged prior definition"})
    with pytest.raises(ValueError, match="unverified legacy cost data"):
        batch._budget_member_evidence("base", SimpleNamespace(sha="member"))


def test_every_job_without_a_reason_is_named_at_once(monkeypatch, tmp_path):
    # The batch tool named only the first such job, so a pull request
    # missing two records was refused twice, one build apart.
    before = {"jobs": {name: {"runs-on": "ubuntu-latest", "steps": [{"run": "echo before"}]}
                       for name in ("lint", "test")}}
    current = copy.deepcopy(before)
    for name in ("lint", "test"):
        current["jobs"][name]["steps"][0]["run"] = "echo after"
    old = ci_budget.definition_fingerprints("ci.yml", before)
    budget = {"ci.yml": {"jobs": {"lint": {"minutes": 1.0}, "test": {"minutes": 1.0}}, "measured_on": [1, 2]}}
    baseline = json.dumps({"schema": 1, "workflows": {"ci.yml": old}})
    data = {("base", batch.CI_FINGERPRINTS): baseline, ("common", batch.CI_FINGERPRINTS): baseline,
            ("member", batch.CI_FINGERPRINTS): baseline,
            ("base", ".github/workflows/ci.yml"): yaml.safe_dump(before),
            ("common", ".github/workflows/ci.yml"): yaml.safe_dump(before),
            ("member", ".github/workflows/ci.yml"): yaml.safe_dump(current),
            ("common", batch.CI_BUDGET): json.dumps(budget), ("member", batch.CI_BUDGET): json.dumps(budget)}
    monkeypatch.setattr(batch, "_budget_tools", lambda _: (ci_budget, None, None))
    monkeypatch.setattr(batch, "_budget_text", lambda rev, path: data.get((rev, path)))
    monkeypatch.setattr(batch, "_out", lambda *args: "common" if args[0] == "merge-base" else str(tmp_path.resolve()))
    monkeypatch.setattr(batch, "_budget_records", lambda rev, module: [])
    with pytest.raises(ValueError, match=r"ci\.yml/lint, ci\.yml/test changed without a reviewed cost reason; "
                                         r"run ci_budget\.py accept for each"):
        batch._budget_member_evidence("base", SimpleNamespace(sha="member"))



# #2210: an accept binds the baseline at the PR's merge base, but the member
# lands on the batch base. A batch that moved the lane in between leaves the
# accept stale, and the regenerated baseline would hide the unreviewed cost.

STALE = "master (base) moved this lane since the PR's merge base"
FIX = ("merge master into the PR, rerun `python rust/ci/ci_budget.py accept --workflow ci.yml --job test "
       "--reason \"...\"`, push, then re-apply the label")


def _moved_base(data, name="ci.yml", run="echo moved", *, baseline=True, workflow=True):
    moved = {"jobs": {"test": {"runs-on": "ubuntu-latest", "steps": [{"run": run}]}}}
    fingerprints = ci_budget.definition_fingerprints(name, moved)
    if workflow:
        data[("base", f".github/workflows/{name}")] = yaml.safe_dump(moved)
    if baseline:
        data[("base", batch.CI_FINGERPRINTS)] = json.dumps({"schema": 1, "workflows": {name: fingerprints}})
    return fingerprints


@pytest.mark.parametrize("repointed", [False, True])
def test_an_accept_a_moved_base_made_stale_is_refused(monkeypatch, tmp_path, repointed):
    data, records, old, new = setup_reader(monkeypatch, tmp_path)
    moved = _moved_base(data)
    monkeypatch.setattr(batch, "_is_ancestor", lambda ancestor, descendant: True)
    # Re-pointing `before` by hand without merging master still lands a
    # merged definition neither side accepted.
    before = moved["test"] if repointed else old["test"]
    records.append({"workflow": "ci.yml", "job": "test", "before": before,
                    "fingerprint": new["test"], "reason": "prints one line"})
    with pytest.raises(ValueError) as refused:
        batch._budget_member_evidence("base", SimpleNamespace(sha="member"))
    message = str(refused.value)
    assert message.startswith(STALE), message
    assert (f"ci.yml/test: the PR changed it from baseline {old['test']}, the base's baseline is now "
            f"{moved['test']}; its accept names before {before}") in message
    assert message.endswith(FIX)


def test_a_stale_lane_with_no_accept_says_so(monkeypatch, tmp_path):
    data, _, old, _ = setup_reader(monkeypatch, tmp_path)
    moved = _moved_base(data)
    monkeypatch.setattr(batch, "_is_ancestor", lambda ancestor, descendant: True)
    with pytest.raises(ValueError, match=f"ci.yml/test: the PR changed it from baseline {old['test']}, the "
                                         f"base's baseline is now {moved['test']}; it has no accept"):
        batch._budget_member_evidence("base", SimpleNamespace(sha="member"))


def test_a_baseline_the_base_moved_under_the_same_definition_is_refused(monkeypatch, tmp_path):
    # The base's baseline moved while its workflow text did not (a stacked
    # child whose merge base is its landed parent's head): the accept's
    # `before` is still not the baseline the merged tree is checked against.
    data, records, old, new = setup_reader(monkeypatch, tmp_path)
    moved = _moved_base(data, workflow=False)
    monkeypatch.setattr(batch, "_is_ancestor", lambda ancestor, descendant: True)
    records.append({"workflow": "ci.yml", "job": "test", "before": old["test"],
                    "fingerprint": new["test"], "reason": "prints one line"})
    with pytest.raises(ValueError, match=f"the base's baseline is now {moved['test']}"):
        batch._budget_member_evidence("base", SimpleNamespace(sha="member"))


def test_a_definition_the_base_moved_under_the_same_baseline_is_refused(monkeypatch, tmp_path):
    # The base's workflow moved while its baseline did not (a base from
    # before generated baselines, or a hand-edited one): the merged lane is
    # still not the one the accept named.
    data, records, old, new = setup_reader(monkeypatch, tmp_path)
    _moved_base(data, baseline=False)
    monkeypatch.setattr(batch, "_is_ancestor", lambda ancestor, descendant: True)
    records.append({"workflow": "ci.yml", "job": "test", "before": old["test"],
                    "fingerprint": new["test"], "reason": "prints one line"})
    with pytest.raises(ValueError, match="the base has since changed the job's definition; its accept names before"):
        batch._budget_member_evidence("base", SimpleNamespace(sha="member"))


def test_a_base_from_before_generated_baselines_names_the_moved_definition(monkeypatch, tmp_path):
    # The conductor's item 5: such a base has no baseline to be "now" none.
    data, records, old, new = setup_reader(monkeypatch, tmp_path)
    _moved_base(data, baseline=False)
    data[("base", batch.CI_FINGERPRINTS)] = None
    monkeypatch.setattr(batch, "_is_ancestor", lambda ancestor, descendant: True)
    with pytest.raises(ValueError) as refused:
        batch._budget_member_evidence("base", SimpleNamespace(sha="member"))
    assert "the base has since changed the job's definition; it has no accept" in str(refused.value)
    assert "baseline is now" not in str(refused.value)


@pytest.mark.parametrize("path, words", [
    (batch.CI_FINGERPRINTS, "CI budget baseline cannot be read"),
    (batch.CI_BUDGET, "CI budget cannot be read"),
])
def test_a_base_naming_a_workflow_outside_the_workflows_directory_refuses_the_build(monkeypatch, tmp_path, path, words):
    # The conductor's item 4: the base's names are the base's, so a bad one
    # refuses the build rather than dropping every member in turn.
    data, _, old, _ = setup_reader(monkeypatch, tmp_path)
    if path == batch.CI_FINGERPRINTS:
        data[("base", path)] = json.dumps({"schema": 1, "workflows": {"ci.yml": old, "../x.yml": {}}})
    else:
        data[("base", path)] = json.dumps({"x/y.yml": {"jobs": {}}})
    with pytest.raises(batch.Refusal, match=rf"the batch base base's {words} \(CI budget workflow names must be "
                                            r"YAML basenames\)"):
        batch._budget_member_evidence("base", SimpleNamespace(sha="member"))


def test_a_stacked_base_says_to_wait_for_the_open_batch(monkeypatch, tmp_path):
    data, records, old, new = setup_reader(monkeypatch, tmp_path)
    _moved_base(data)
    monkeypatch.setattr(batch, "_is_ancestor", lambda ancestor, descendant: False)
    records.append({"workflow": "ci.yml", "job": "test", "before": old["test"],
                    "fingerprint": new["test"], "reason": "prints one line"})
    with pytest.raises(ValueError, match=r"^the open batch at base moved this lane .*; once the open batch "
                                         r"at base lands, merge master into the PR"):
        batch._budget_member_evidence("base", SimpleNamespace(sha="member"))


def test_a_lane_only_the_base_budgets_is_judged_too(monkeypatch, tmp_path):
    # Master newly budgeted a workflow the PR edits; the PR's own tree never
    # judged it, so the batch must.
    data, _, _, _ = setup_reader(monkeypatch, tmp_path)
    before = {"jobs": {"test": {"runs-on": "ubuntu-latest", "steps": [{"run": "echo w"}]}}}
    for rev in ("base", "common"):
        data[(rev, ".github/workflows/w.yml")] = yaml.safe_dump(before)
    data[("member", ".github/workflows/w.yml")] = yaml.safe_dump(
        {"jobs": {"test": {"runs-on": "ubuntu-latest", "steps": [{"run": "echo w edited"}]}}})
    baseline = json.loads(data[("base", batch.CI_FINGERPRINTS)])
    baseline["workflows"]["w.yml"] = ci_budget.definition_fingerprints("w.yml", before)
    data[("base", batch.CI_FINGERPRINTS)] = json.dumps(baseline)
    data[("base", batch.CI_BUDGET)] = json.dumps({"w.yml": {"jobs": {"test": {"minutes": 1.0}}}})
    data[("member", ".github/workflows/ci.yml")] = data[("common", ".github/workflows/ci.yml")]
    monkeypatch.setattr(batch, "_is_ancestor", lambda ancestor, descendant: True)
    with pytest.raises(ValueError, match=r"w\.yml/test: the PR changed it from baseline none"):
        batch._budget_member_evidence("base", SimpleNamespace(sha="member"))
    assert batch._budget_changed_lanes("base", "member") == {
        "w.yml/test": ci_budget.definition_fingerprints("w.yml", yaml.safe_load(data[("member", ".github/workflows/w.yml")]))["test"]}


@pytest.mark.parametrize("change", ["edit", "removal"])
def test_a_lane_change_the_base_already_holds_needs_no_accept(monkeypatch, tmp_path, change):
    # Near miss: master landed the same change (or removed the same job), so
    # the merge leaves the lane as the base has it.
    data, _, _, new = setup_reader(monkeypatch, tmp_path)
    if change == "removal":
        data[("member", ".github/workflows/ci.yml")] = yaml.safe_dump({"jobs": {}})
        data[("base", ".github/workflows/ci.yml")] = yaml.safe_dump({"jobs": {}})
        data[("base", batch.CI_FINGERPRINTS)] = json.dumps({"schema": 1, "workflows": {"ci.yml": {}}})
    else:
        data[("base", ".github/workflows/ci.yml")] = data[("member", ".github/workflows/ci.yml")]
        data[("base", batch.CI_FINGERPRINTS)] = json.dumps({"schema": 1, "workflows": {"ci.yml": new}})
    assert batch._budget_member_evidence("base", SimpleNamespace(sha="member")) == []


def test_a_base_that_moved_another_lane_still_admits_the_member(monkeypatch, tmp_path):
    # Near miss: master moved job `lint`, the member changed only `test`.
    data, records, old, new = setup_reader(monkeypatch, tmp_path)
    lint = {"runs-on": "ubuntu-latest", "steps": [{"run": "echo lint"}]}
    for rev in ("common", "member"):
        workflow = yaml.safe_load(data[(rev, ".github/workflows/ci.yml")])
        workflow["jobs"]["lint"] = lint
        data[(rev, ".github/workflows/ci.yml")] = yaml.safe_dump(workflow)
    base = yaml.safe_load(data[("common", ".github/workflows/ci.yml")])
    base["jobs"]["lint"] = {"runs-on": "ubuntu-latest", "steps": [{"run": "echo lint moved"}]}
    data[("base", ".github/workflows/ci.yml")] = yaml.safe_dump(base)
    common = ci_budget.definition_fingerprints("ci.yml", yaml.safe_load(data[("common", ".github/workflows/ci.yml")]))
    data[("common", batch.CI_FINGERPRINTS)] = data[("member", batch.CI_FINGERPRINTS)] = json.dumps(
        {"schema": 1, "workflows": {"ci.yml": common}})
    data[("base", batch.CI_FINGERPRINTS)] = json.dumps(
        {"schema": 1, "workflows": {"ci.yml": ci_budget.definition_fingerprints("ci.yml", base)}})
    records.append({"workflow": "ci.yml", "job": "test", "before": old["test"],
                    "fingerprint": new["test"], "reason": "prints one line"})
    assert batch._budget_member_evidence("base", SimpleNamespace(sha="member")) == []


def test_a_member_changing_no_lane_is_admitted_on_a_moved_base(monkeypatch, tmp_path):
    data, _, _, _ = setup_reader(monkeypatch, tmp_path)
    data[("member", ".github/workflows/ci.yml")] = data[("common", ".github/workflows/ci.yml")]
    _moved_base(data)
    assert batch._budget_member_evidence("base", SimpleNamespace(sha="member")) == []


def test_a_legacy_branch_onto_a_generated_baseline_must_merge_master(monkeypatch, tmp_path):
    data, _, old, _ = setup_reader(monkeypatch, tmp_path, legacy=True)
    data[("base", batch.CI_FINGERPRINTS)] = json.dumps({"schema": 1, "workflows": {"ci.yml": old}})
    monkeypatch.setattr(batch, "_is_ancestor", lambda ancestor, descendant: True)
    with pytest.raises(ValueError, match=r"ci\.yml/test changed on a branch forked before CI budget baselines "
                                         r"were generated.*merge master into the PR"):
        batch._budget_member_evidence("base", SimpleNamespace(sha="member"))


@pytest.mark.parametrize("text", ["{not json", "null", "[]"])
def test_an_unreadable_base_baseline_refuses_the_build_not_the_member(monkeypatch, tmp_path, text):
    # A file that exists is parsed: JSON null is not "no baseline yet".
    data, _, _, _ = setup_reader(monkeypatch, tmp_path)
    data[("base", batch.CI_FINGERPRINTS)] = text
    with pytest.raises(batch.Refusal, match=r"the batch base base's CI budget baseline cannot be read"):
        batch._budget_member_evidence("base", SimpleNamespace(sha="member"))


def test_an_unreadable_base_workflow_refuses_the_build_not_the_member(monkeypatch, tmp_path):
    data, _, _, _ = setup_reader(monkeypatch, tmp_path)
    data[("base", ".github/workflows/ci.yml")] = "jobs: [unclosed\n"
    with pytest.raises(batch.Refusal, match=r"the batch base base's CI workflows cannot be read"):
        batch._budget_member_evidence("base", SimpleNamespace(sha="member"))


@pytest.mark.parametrize("text, words", [
    ("jobs: [unclosed\n", r"ci\.yml is not valid YAML at member"),
    ("jobs:\n  test: 5\n", r"ci\.yml at member has invalid workflow data"),
    ("jobs:\n  test:\n    needs: 5\n", r"ci\.yml at member has a malformed job definition"),
])
def test_a_malformed_member_workflow_is_refused_with_its_name(monkeypatch, tmp_path, text, words):
    data, _, _, _ = setup_reader(monkeypatch, tmp_path)
    data[("member", ".github/workflows/ci.yml")] = text
    with pytest.raises(ValueError, match=words):
        batch._budget_member_evidence("base", SimpleNamespace(sha="member"))


@pytest.mark.parametrize("budget", ["[]", '{"ci.yml": []}'])
def test_a_malformed_member_budget_is_refused_not_a_crash(monkeypatch, tmp_path, budget):
    data, _, _, _ = setup_reader(monkeypatch, tmp_path)
    data[("member", batch.CI_BUDGET)] = budget
    with pytest.raises(ValueError, match="is not a JSON object"):
        batch._budget_member_evidence("base", SimpleNamespace(sha="member"))


def _two_members(monkeypatch, tmp_path, run="echo other"):
    data, records, old, new = setup_reader(monkeypatch, tmp_path)
    data[("other", ".github/workflows/ci.yml")] = yaml.safe_dump(
        {"jobs": {"test": {"runs-on": "ubuntu-latest", "steps": [{"run": run}]}}})
    data[("other", batch.CI_BUDGET)] = data[("member", batch.CI_BUDGET)]
    return SimpleNamespace(sha="member", number=11), SimpleNamespace(sha="other", number=10)


def _workflow(run):
    return {"jobs": {"test": {"runs-on": "ubuntu-latest", "steps": [{"run": run}]}}}


def _merged(monkeypatch, tmp_path, *, so_far="echo other", head="echo combined"):
    """The batch so far (`before`, holding #10's change) and the head after
    #11's merge, with each tree's own accepts."""
    member, other = _two_members(monkeypatch, tmp_path)
    data, records = {}, {}
    original = batch._budget_text
    budget = original("member", batch.CI_BUDGET)
    for rev, run in (("before", so_far), ("HEAD", head)):
        data[(rev, ".github/workflows/ci.yml")] = yaml.safe_dump(_workflow(run))
        data[(rev, batch.CI_BUDGET)] = budget
    monkeypatch.setattr(batch, "_budget_text", lambda rev, path: data.get((rev, path), original(rev, path)))
    monkeypatch.setattr(batch, "_budget_records", lambda rev, module: records.get(rev, []))
    monkeypatch.setattr(batch, "_is_ancestor", lambda ancestor, descendant: False)
    calls = []
    monkeypatch.setattr(batch, "git", lambda *args, **kwargs: calls.append(args))
    plan = SimpleNamespace(base_sha="base", merged=[other], dropped=[])
    return plan, member, data, records, calls


def _accept(run_before, run_after, name="ci.yml", job="test"):
    fingerprint = lambda run: ci_budget.definition_fingerprints(name, _workflow(run))[job]
    return {"workflow": name, "job": job, "before": fingerprint(run_before), "fingerprint": fingerprint(run_after),
            "reason": "reviewed"}


def test_a_member_merging_into_a_definition_no_accept_covers_is_dropped(monkeypatch, tmp_path):
    # Two members edit one job; git merges the edits into a third definition.
    plan, member, _, records, calls = _merged(monkeypatch, tmp_path)
    records["before"] = [_accept("echo before", "echo other")]
    records["HEAD"] = [_accept("echo before", "echo other"), _accept("echo before", "echo after")]
    assert batch._undo_merge_if_budget_unaccepted(plan, member, "before") is True
    assert calls == [("reset", "-q", "--hard", "before")]
    reason = plan.dropped[0].reason
    assert reason.startswith("CI budget metadata refused: merged onto the batch so far, it leaves a CI lane no "
                             "accept covers (ci.yml/test: the open batch at base's baseline is "), reason
    assert ("; #10 merged earlier in this batch changes ci.yml/test too, so each accept covers only its own "
            "definition") in reason
    assert reason.endswith("; once this batch lands, merge master into the PR; if `python rust/ci/ci_budget.py "
                           "check` then names the lane, rerun `python rust/ci/ci_budget.py accept --workflow ci.yml "
                           "--job test --reason \"...\"`; push, then re-apply the label")


def test_a_merge_landing_its_own_accepted_definition_stays(monkeypatch, tmp_path):
    # Near miss, the conductor's case (b): a stacked child of an older parent
    # head. The merge gives the child's definition, which its accept covers.
    plan, member, _, records, calls = _merged(monkeypatch, tmp_path, head="echo after")
    records["before"] = [_accept("echo before", "echo other")]
    records["HEAD"] = [_accept("echo before", "echo other"), _accept("echo before", "echo after")]
    assert batch._undo_merge_if_budget_unaccepted(plan, member, "before") is False
    assert calls == [] and plan.dropped == []


def test_a_member_removing_an_accept_an_earlier_member_needs_is_dropped(monkeypatch, tmp_path):
    plan, member, _, records, calls = _merged(monkeypatch, tmp_path, head="echo other")
    records["before"] = [_accept("echo before", "echo other")]
    records["HEAD"] = []
    assert batch._undo_merge_if_budget_unaccepted(plan, member, "before") is True
    reason = plan.dropped[0].reason
    # The conductor's item 4: the fix is to restore it, not to re-accept.
    assert "ci.yml/test: the merge removes the accept binding the open batch at base's baseline " in reason, reason
    assert reason.endswith("; restore the accept the PR removed for ci.yml/test, push, then re-apply the label")
    assert "merged earlier" not in reason and "rerun" not in reason


def test_a_drop_lists_only_the_accepts_that_bear_on_the_lane(monkeypatch, tmp_path):
    # The conductor's item 3: an accept between two other definitions says
    # nothing about this one.
    plan, member, _, records, _ = _merged(monkeypatch, tmp_path)
    records["before"] = [_accept("echo before", "echo other")]
    records["HEAD"] = [_accept("echo before", "echo other"), _accept("echo x", "echo y")]
    assert batch._undo_merge_if_budget_unaccepted(plan, member, "before") is True
    fingerprint = lambda run: ci_budget.definition_fingerprints("ci.yml", _workflow(run))["test"]
    reason = plan.dropped[0].reason
    assert f"{fingerprint('echo before')} -> {fingerprint('echo other')}" in reason
    assert fingerprint("echo x") not in reason, reason


def test_an_unreadable_earlier_member_only_loses_its_name_in_the_reason(monkeypatch, tmp_path):
    # The conductor's item 4: naming earlier members is a courtesy, so an
    # error there does not replace the uncovered lane as the reason.
    plan, member, _, records, _ = _merged(monkeypatch, tmp_path)
    records["before"] = [_accept("echo before", "echo other")]
    records["HEAD"] = [_accept("echo before", "echo other"), _accept("echo before", "echo after")]
    monkeypatch.setattr(batch, "_budget_changed_lanes", lambda *args: (_ for _ in ()).throw(ValueError("x")))
    assert batch._undo_merge_if_budget_unaccepted(plan, member, "before") is True
    reason = plan.dropped[0].reason
    assert "it leaves a CI lane no accept covers (ci.yml/test:" in reason and "merged earlier" not in reason, reason


def test_an_unreadable_accept_on_the_base_refuses_the_build_as_the_bases(monkeypatch, tmp_path):
    # The conductor's item 5: it skipped every per-merge check, and the
    # backstop then blamed the member. The merged tree is still uncovered
    # (the combined definition), so the base's unreadable accept is the cause.
    plan, member, _, records, calls = _merged(monkeypatch, tmp_path)

    def read(rev, module):
        if rev in ("before", "base"):
            raise ValueError("invalid acceptance schema")
        return []

    monkeypatch.setattr(batch, "_budget_records", read)
    with pytest.raises(batch.Refusal, match=r"the batch base base's CI budget accepts or workflows cannot be "
                                            r"read \(invalid acceptance schema\); fix them there"):
        batch._undo_merge_if_budget_unaccepted(plan, member, "before")
    assert calls == []


@pytest.mark.parametrize("head", ["echo before", "echo other"])
def test_a_member_repairing_an_unreadable_base_accept_is_not_refused(monkeypatch, tmp_path, head):
    # Conductor round 3: the merged tree reads clean (no lane uncovered), so
    # neither the per-merge check nor the backstop blames the base, which
    # only a batch could repair.
    plan, member, data, records, calls = _merged(monkeypatch, tmp_path, so_far="echo before", head=head)
    records["HEAD"] = [_accept("echo before", "echo other")]

    def read(rev, module):
        if rev in ("before", "base"):
            raise ValueError("invalid acceptance schema")
        return records.get(rev, [])

    monkeypatch.setattr(batch, "_budget_records", read)
    assert batch._undo_merge_if_budget_unaccepted(plan, member, "before") is False
    assert calls == [] and plan.dropped == []
    data[("HEAD", batch.CI_BUDGET)] = data[("before", batch.CI_BUDGET)]
    monkeypatch.setattr(batch, "_budget_member_evidence", lambda base, member: [])
    plan.merged = [member]
    assert batch._regenerate_budget(plan, tmp_path.resolve()) == {batch.CI_FINGERPRINTS}


def test_the_backstop_refuses_an_unreadable_base_accept_when_the_head_is_uncovered(monkeypatch, tmp_path):
    plan, member, data, records, _ = _merged(monkeypatch, tmp_path)

    def read(rev, module):
        if rev == "base":
            raise ValueError("invalid acceptance schema")
        return []

    monkeypatch.setattr(batch, "_budget_records", read)
    monkeypatch.setattr(batch, "_budget_member_evidence", lambda base, member: [])
    with pytest.raises(batch.Refusal, match=r"the batch base base's CI budget accepts or workflows cannot be read"):
        batch._regenerate_budget(plan, tmp_path.resolve())


def test_a_judgement_is_remembered_by_the_budget_inputs_it_read(monkeypatch, tmp_path):
    plan, _, _, _, _ = _merged(monkeypatch, tmp_path)
    entries = {"one": "040000 tree " + "a" * 40 + "	.github/workflows", "two": "040000 tree " + "b" * 40
               + "	.github/workflows", "bare": str(tmp_path)}
    monkeypatch.setattr(batch, "_out", lambda *args: entries[args[1]])
    reads = []
    monkeypatch.setattr(batch, "_budget_unaccepted", lambda rev, recorded, module: reads.append(rev) or ({}, []))
    for rev in ("one", "one", "two", "one", "bare", "bare"):
        batch._budget_uncovered(plan, rev)
    # Read once per distinct input set; output that is not a tree listing is never remembered.
    assert reads == ["one", "two", "bare", "bare"]


def test_a_scope_helper_edit_moving_a_new_matrix_job_drops_the_member(monkeypatch, tmp_path):
    # The conductor's item 2: #11 adds a scope-matrix job its accept binds
    # with one parity_scope.py; #10's edit of the helper moves that job's
    # definition, and no member changed the same lane name.
    plan, member, data, records, calls = _merged(monkeypatch, tmp_path, so_far="echo before", head="echo before")
    plan.merged = []
    rust = {"jobs": {"parity": {"runs-on": "ubuntu-latest", "needs": "scope", "strategy": {
        "matrix": {"shard": "${{ fromJSON(needs.scope.outputs.parity) }}"}}, "steps": [{"run": "x"}]}}}
    budget = json.loads(data[("HEAD", batch.CI_BUDGET)])
    budget["rust.yml"] = {"jobs": {"parity": {"minutes": 1.0}}}
    for rev, scope in (("before", "scope one\n"), ("HEAD", "scope two\n")):
        data[(rev, ".github/workflows/rust.yml")] = yaml.safe_dump(rust)
        data[(rev, batch.CI_SCOPE_CODE)] = scope
        data[(rev, batch.CI_BUDGET)] = json.dumps(budget)
    accepted = ci_budget.definition_fingerprints("rust.yml", rust, "scope one\n")["parity"]
    records["before"] = records["HEAD"] = [{"workflow": "rust.yml", "job": "parity", "before": None,
                                             "fingerprint": accepted, "reason": "new shard"}]
    assert batch._undo_merge_if_budget_unaccepted(plan, member, "before") is True
    reason = plan.dropped[0].reason
    assert "rust.yml/parity: the open batch at base's baseline is none" in reason and "merged earlier" not in reason, reason


def test_an_unaccepted_lane_the_batch_so_far_already_had_is_not_the_members(monkeypatch, tmp_path):
    plan, member, data, records, calls = _merged(monkeypatch, tmp_path, so_far="echo combined")
    data[("HEAD", "member-only.txt")] = "x"
    assert batch._undo_merge_if_budget_unaccepted(plan, member, "before") is False
    assert calls == []


def test_a_merge_touching_no_budget_input_reads_nothing(monkeypatch, tmp_path):
    plan, member, _, _, calls = _merged(monkeypatch, tmp_path)
    monkeypatch.setattr(batch, "_out", lambda *args: "" if args[0] == "diff" else "common")
    monkeypatch.setattr(batch, "_budget_unaccepted", lambda *args: pytest.fail("read with no budget input changed"))
    assert batch._undo_merge_if_budget_unaccepted(plan, member, "before") is False


def test_a_base_without_generated_baselines_skips_the_merge_check(monkeypatch, tmp_path):
    plan, member, data, _, _ = _merged(monkeypatch, tmp_path)
    original = batch._budget_text
    monkeypatch.setattr(batch, "_budget_text",
                        lambda rev, path: None if (rev, path) == ("base", batch.CI_FINGERPRINTS) else original(rev, path))
    monkeypatch.setattr(batch, "_out", lambda *args: pytest.fail("diffed with no baseline to bind"))
    assert batch._undo_merge_if_budget_unaccepted(plan, member, "before") is False


def test_an_unreadable_merged_head_drops_the_member_with_the_cause(monkeypatch, tmp_path):
    plan, member, data, _, calls = _merged(monkeypatch, tmp_path)
    data[("HEAD", ".github/workflows/ci.yml")] = "jobs: [unclosed\n"
    assert batch._undo_merge_if_budget_unaccepted(plan, member, "before") is True
    assert plan.dropped[0].reason == ("CI budget metadata refused: merged onto the batch so far, "
                                      "ci.yml is not valid YAML at HEAD")


def test_an_unreadable_batch_so_far_is_left_to_the_head_backstop(monkeypatch, tmp_path):
    plan, member, data, _, calls = _merged(monkeypatch, tmp_path)
    data[("before", ".github/workflows/ci.yml")] = "jobs: [unclosed\n"
    assert batch._undo_merge_if_budget_unaccepted(plan, member, "before") is False
    assert calls == []


def test_the_merged_head_backstop_refuses_an_unaccepted_lane(monkeypatch, tmp_path):
    # Whatever path admitted it, the head never regenerates a baseline over
    # a lane no accept binds to the base's baseline.
    data, records, old, new = setup_reader(monkeypatch, tmp_path)
    moved = _moved_base(data)
    monkeypatch.setattr(batch, "_is_ancestor", lambda ancestor, descendant: True)
    records.append({"workflow": "ci.yml", "job": "test", "before": old["test"],
                    "fingerprint": new["test"], "reason": "prints one line"})
    data[("HEAD", batch.CI_BUDGET)] = data[("member", batch.CI_BUDGET)]
    data[("HEAD", ".github/workflows/ci.yml")] = yaml.safe_dump(_workflow("echo combined"))
    # The conductor's case (c): #13 made the edit the base already holds, so
    # it changed nothing that lands and is not blamed.
    data[("held", ".github/workflows/ci.yml")] = data[("base", ".github/workflows/ci.yml")]
    monkeypatch.setattr(batch, "_budget_member_evidence", lambda base, member: [])
    written = []
    monkeypatch.setattr(batch, "git", lambda *args, **kwargs: written.append(args))
    bystander = SimpleNamespace(sha="common", number=12)   # changed no lane
    plan = SimpleNamespace(base_sha="base", merged=[SimpleNamespace(sha="member", number=11), bystander,
                                                    SimpleNamespace(sha="held", number=13)])
    with pytest.raises(batch.Refusal) as refused:
        batch._regenerate_budget(plan, tmp_path.resolve())
    assert str(refused.value) == (
        "the merged batch head changes ci.yml/test with no accept binding master (base)'s baseline to the merged "
        "definition (changed by #11); leave those members out of the next build, then each must " + FIX
        + ". Nothing was committed")
    assert written == [] and not (tmp_path / batch.CI_FINGERPRINTS).exists()
    # Near miss: an accept from the base's baseline to the merged definition.
    combined = ci_budget.definition_fingerprints("ci.yml", yaml.safe_load(data[("HEAD", ".github/workflows/ci.yml")]))
    records.append({"workflow": "ci.yml", "job": "test", "before": moved["test"],
                    "fingerprint": combined["test"], "reason": "re-accepted after merging master"})
    assert batch._regenerate_budget(plan, tmp_path.resolve()) == {batch.CI_FINGERPRINTS}


def test_the_backstop_names_a_bases_own_unaccepted_lane_as_the_bases(monkeypatch, tmp_path):
    # The conductor's item 3: no member changed it, so leaving members out
    # would not help; the stacked wording waits for the open batch.
    data, _, _, _ = setup_reader(monkeypatch, tmp_path)
    _moved_base(data, baseline=False)
    data[("HEAD", batch.CI_BUDGET)] = data[("member", batch.CI_BUDGET)]
    data[("HEAD", ".github/workflows/ci.yml")] = data[("base", ".github/workflows/ci.yml")]
    monkeypatch.setattr(batch, "_is_ancestor", lambda ancestor, descendant: False)
    monkeypatch.setattr(batch, "_budget_member_evidence", lambda base, member: [])
    monkeypatch.setattr(batch, "git", lambda *args, **kwargs: None)
    plan = SimpleNamespace(base_sha="base", merged=[SimpleNamespace(sha="common", number=12)])
    with pytest.raises(batch.Refusal) as refused:
        batch._regenerate_budget(plan, tmp_path.resolve())
    assert str(refused.value) == ("the open batch at base's own workflows differ from its baseline at ci.yml/test "
                                  "with no accept binding the two, which no member caused; fix that there before "
                                  "building. Nothing was committed")


def test_the_backstop_on_a_stacked_base_waits_for_the_open_batch(monkeypatch, tmp_path):
    data, records, old, new = setup_reader(monkeypatch, tmp_path)
    data[("HEAD", batch.CI_BUDGET)] = data[("member", batch.CI_BUDGET)]
    data[("HEAD", ".github/workflows/ci.yml")] = yaml.safe_dump(_workflow("echo combined"))
    monkeypatch.setattr(batch, "_is_ancestor", lambda ancestor, descendant: False)
    monkeypatch.setattr(batch, "_budget_member_evidence", lambda base, member: [])
    monkeypatch.setattr(batch, "git", lambda *args, **kwargs: None)
    plan = SimpleNamespace(base_sha="base", merged=[SimpleNamespace(sha="member", number=11)])
    with pytest.raises(batch.Refusal, match=r"\(changed by #11\); leave those members out of the next build, then "
                                            r"once the open batch at base lands, each must merge master into the PR"):
        batch._regenerate_budget(plan, tmp_path.resolve())


def test_the_backstop_refuses_a_malformed_base_baseline_as_the_bases(monkeypatch, tmp_path):
    data, _, _, _ = setup_reader(monkeypatch, tmp_path)
    data[("HEAD", batch.CI_BUDGET)] = data[("member", batch.CI_BUDGET)]
    data[("base", batch.CI_FINGERPRINTS)] = "null"
    monkeypatch.setattr(batch, "_budget_member_evidence", lambda base, member: [])
    monkeypatch.setattr(batch, "git", lambda *args, **kwargs: None)
    plan = SimpleNamespace(base_sha="base", merged=[])
    with pytest.raises(batch.Refusal, match=r"the batch base base's CI budget baseline cannot be read"):
        batch._regenerate_budget(plan, tmp_path.resolve())
