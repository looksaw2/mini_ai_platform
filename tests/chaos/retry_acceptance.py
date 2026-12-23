"""Exercise real post-commit response loss. Exit 1 if any retry breaks the contract."""
from contextlib import contextmanager
import json
import os
import subprocess
import sys
from time import monotonic

from acceptance import Lab, check, http, snapshot, wait


NAMESPACE = "mini-ai-retry"
CLIENT = "retry-client"
CLIENT_REQUEST = """
import http.client, json, sys
host, path, body, key = sys.argv[1:]
conn = http.client.HTTPConnection(host, 8080, timeout=12)
response_status = None
try:
    headers = {"Content-Type":"application/json", "Connection":"close"}
    if key:
        headers["Idempotency-Key"] = key
    conn.request("POST", "/api/v1" + path, body or None, headers)
    response = conn.getresponse()
    response_status = response.status
    print(json.dumps({"status": response_status, "body": json.loads(response.read())}))
except TimeoutError:
    print(json.dumps({"timeout": True, "response_status": response_status}))
finally:
    conn.close()
"""


class RetryLab(Lab):
    def sql(self, statement):
        return self.k("exec", "deploy/postgres", "--", "psql", "-X", "-U", "postgres",
                      "-d", "postgres", "-v", "ON_ERROR_STOP=1", "-tAc", statement).strip()

    def endpoint(self, pod):
        return self.get("pod", pod)["status"]["podIP"]

    def request(self, pod, path, payload, key=""):
        return self.command + ["exec", CLIENT, "--", "python3", "-c", CLIENT_REQUEST,
                               self.endpoint(pod), path, payload, key]

    @contextmanager
    def guard(self):
        process = subprocess.Popen(self.command + ["exec", "-i", "deploy/postgres", "--",
                                   "env", "PGAPPNAME=chaos-reply-guard", "psql", "-X", "-qAt",
                                   "-U", "postgres", "-d", "postgres"],
                                   stdin=subprocess.PIPE, stdout=subprocess.DEVNULL, text=True)
        try:
            process.stdin.write("BEGIN; SELECT id FROM public.scheduler_guard WHERE id=1 FOR UPDATE;\n")
            process.stdin.flush()
            pid = wait("PostgreSQL guard held", lambda: self.sql(
                "SELECT pid FROM pg_stat_activity WHERE application_name='chaos-reply-guard'"
                " AND state='idle in transaction' AND query LIKE 'SELECT id FROM public.scheduler_guard%'"))
            yield int(pid), process
        finally:
            if process.poll() is None:
                process.stdin.write("ROLLBACK;\n\\q\n")
                process.stdin.flush()
                process.wait(timeout=10)
            process.stdin.close()

    def observe(self, base):
        rows = self.rows()
        counts = {"node-a": 0, "node-b": 0}
        for row in rows:
            if row["status"] == "RUNNING":
                counts[row["assigned_node_id"]] += row["gpu_count"]
        snapshot(base, rows, counts)
        return rows, counts


def write(lab, pod, path, payload, key=""):
    result = subprocess.run(lab.request(pod, path, payload, key), capture_output=True,
                            check=True, timeout=25, text=True)
    return json.loads(result.stdout)


def seed(lab, pod, *counts):
    for index, count in enumerate(counts):
        result = write(lab, pod, "/tasks", json.dumps({"name": f"seed-{index}", "gpu_count": count}))
        check(result["status"] == 201, result)


def lose_reply(lab, pod, path, body, key, committed):
    with lab.guard() as (pid, guard):
        start = monotonic()
        pending = subprocess.Popen(lab.request(pod, path, body, key),
                                   stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        fault = None
        try:
            wait("API writer waiting behind guard", lambda: lab.sql(
                "SELECT pid FROM pg_stat_activity WHERE wait_event_type='Lock' "
                f"AND {pid} = ANY(pg_blocking_pids(pid)) "
                "AND query LIKE 'SELECT id FROM scheduler_guard%'"), seconds=8)
            fault = lab.fault("retry-response-partition.json",
                              selector={"namespaces": [lab.ns], "pods": {lab.ns: [pod]}})
            wait("response path partition is injected", lambda: lab.injected(fault), seconds=8)
            check(pending.poll() is None, "Client exited before commit")
            guard.stdin.write("COMMIT;\n\\q\n")
            guard.stdin.flush()
            guard.wait(timeout=6)
            rows = wait("independent SQL sees committed change", lambda: committed(lab.rows()), seconds=8)
            commit_observed_s = round(monotonic() - start, 2)
            check(pending.poll() is None, "Client exited before commit was observed")
            stdout, stderr = pending.communicate(timeout=19)
            check(pending.returncode == 0, stderr)
            result = json.loads(stdout)
            check(result == {"timeout": True, "response_status": None}, result)
            check(lab.injected(fault), "Fault was removed before client timed out")
            return rows, {"commit_observed_s": commit_observed_s,
                          "client_timeout_s": round(monotonic() - start, 2),
                          "received_http_status": result["response_status"]}
        finally:
            if pending.poll() is None:
                pending.terminate()
                pending.communicate(timeout=8)
            if fault:
                lab.k("delete", *fault, "--wait=true", "--timeout=45s")


def matching(rows, name):
    return [row for row in rows if row["name"] == name]


def relevant(rows):
    return [{key: row[key] for key in ("id", "status", "assigned_node_id")} for row in rows]


def submission_case(lab, writer, retry_pod, base, case, fill, cards, expected_status):
    seed(lab, writer, *fill)
    body = json.dumps({"name": case, "gpu_count": cards})
    key = "same-request-" + case
    pre, timing = lose_reply(lab, writer, "/tasks", body, key,
                              lambda rows: matching(rows, case))
    check(len(pre) == 1 and pre[0]["status"] == expected_status, pre)
    _, before = lab.observe(base)
    retry = write(lab, retry_pod, "/tasks", body, key)
    rows, after = lab.observe(base)
    matches = matching(rows, case)
    stored_keys = lab.sql(
        "SELECT idempotency_key || ':' || task_id FROM public.task_submission_keys ORDER BY idempotency_key"
    )
    check(stored_keys == f"{key}:{pre[0]['id']}", stored_keys)
    task = retry.get("body", {}).get("task", {})
    passed = (len(matches) == 1 and before == after and retry.get("status") == 200
              and task.get("id") == pre[0]["id"])
    print(json.dumps({"case": case, "idempotent": passed, **timing,
                      "commit": relevant(pre), "retry_http": retry.get("status"),
                      "retry_id": task.get("id"), "retry_status": task.get("status"),
                      "rows_after_retry": relevant(matches), "occupancy_before": before,
                      "occupancy_after": after}), flush=True)
    return passed


def ending_case(lab, writer, retry_pod, base, action):
    seed(lab, writer, 4, 2, 4)
    initial = lab.rows()
    original, waiting = initial[0]["id"], initial[2]["id"]
    final_status = {"complete": "COMPLETED", "cancel": "CANCELED"}[action]
    path = f"/tasks/{original}/{action}"

    def committed(rows):
        by_id = {r["id"]: r for r in rows}
        return (rows if by_id[original]["status"] == final_status
                and by_id[waiting]["status"] == "RUNNING" else None)

    pre, timing = lose_reply(lab, writer, path, "", "", committed)
    _, before = lab.observe(base)
    retry = write(lab, retry_pod, path, "")
    rows, after = lab.observe(base)
    passed = (retry.get("status") == 200 and retry.get("body", {}).get("outcome") == "already_applied"
              and pre == rows and before == after)
    print(json.dumps({"case": f"replay-{action}", "idempotent": passed, **timing,
                      "retry": retry, "rows_after_retry": relevant(rows),
                      "occupancy_before": before, "occupancy_after": after}), flush=True)
    return passed


def control_case(lab, writer, other, base):
    body = json.dumps({"name": "intentional-identical-input", "gpu_count": 1})
    first = write(lab, writer, "/tasks", body, "distinct-intent-1")
    second = write(lab, other, "/tasks", body, "distinct-intent-2")
    rows, counts = lab.observe(base)
    passed = (first.get("status") == second.get("status") == 201 and len(rows) == 2
              and len({r["id"] for r in rows}) == 2 and sum(counts.values()) == 2)
    print(json.dumps({"case": "distinct-request-keys-control", "passed": passed,
                      "rows_after": relevant(rows), "occupancy_after": counts}), flush=True)
    return passed



def reset(lab):
    # DELETE keeps the simulated GPU inventory intact while cascading task history and keys.
    lab.sql("DELETE FROM public.tasks")


def concurrent_case(lab, writer, other, base):
    body = json.dumps({"name": "concurrent-same-key", "gpu_count": 1})
    key = "concurrent-same-key"
    with lab.guard() as (_, guard):
        pending = [subprocess.Popen(lab.request(pod, "/tasks", body, key),
                                    stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
                   for pod in (writer, other)]
        try:
            wait("both API Pods waiting for the shared PostgreSQL guard", lambda: lab.sql(
                "SELECT count(*) FROM pg_stat_activity WHERE wait_event_type='Lock' "
                "AND cardinality(pg_blocking_pids(pid)) > 0 "
                "AND query LIKE 'SELECT id FROM scheduler_guard%'") == "2", seconds=8)
            guard.stdin.write("COMMIT;\n\\q\n")
            guard.stdin.flush()
            guard.wait(timeout=6)
            responses = []
            for process in pending:
                stdout, stderr = process.communicate(timeout=12)
                check(process.returncode == 0, stderr)
                responses.append(json.loads(stdout))
        finally:
            for process in pending:
                if process.poll() is None:
                    process.terminate()
                    process.communicate(timeout=8)
    rows, occupancy = lab.observe(base)
    check(len(rows) == 1 and occupancy == {"node-a": 0, "node-b": 1}, (rows, occupancy))
    check(sorted(r["status"] for r in responses) == [200, 201], responses)
    check({r["body"]["task"]["id"] for r in responses} == {rows[0]["id"]}, responses)
    check(lab.sql("SELECT count(*) FROM public.task_submission_keys") == "1", "expected one persisted key")
    conflict = write(lab, other, "/tasks", json.dumps({"name": "concurrent-same-key", "gpu_count": 2}), key)
    check(conflict.get("status") == 409 and
          conflict["body"]["error"]["code"] == "IDEMPOTENCY_KEY_CONFLICT", conflict)
    check(lab.observe(base) == (rows, occupancy), "Body conflict changed tasks or occupancy")
    print(json.dumps({"case": "two-pod-concurrent-same-key", "pods": [writer, other],
                      "passed": True, "replies": responses, "body_conflict": conflict,
                      "rows": relevant(rows), "occupancy": occupancy}), flush=True)

def run(concurrent_only=False):
    kubectl = os.environ.get("KUBECTL", "kubectl")
    context = os.environ.get("KUBE_CONTEXT") or subprocess.run(
        [kubectl, "--kubeconfig", os.environ["KUBECONFIG"], "config", "current-context"],
        check=True,
        capture_output=True,
        text=True,
    ).stdout.strip()
    lab = RetryLab(kubectl, context, NAMESPACE)
    namespace = lab.get("namespace", NAMESPACE)
    check(namespace["metadata"]["labels"].get("chaos-retry-fixture") == "true",
          "Refusing to reset anything outside the retry fixture")
    pods = wait("two dedicated API replicas ready", lambda: p if len(p := lab.pods()) == 2 else None)
    writer, other = sorted(pods)
    scenarios = [
        lambda base: submission_case(lab, writer, other, base, "retry-spare-capacity", (), 1, "RUNNING"),
        lambda base: submission_case(lab, writer, writer, base, "retry-full-queue", (4, 2), 1, "QUEUED"),
        lambda base: submission_case(lab, writer, other, base, "retry-last-card", (4, 1), 1, "RUNNING"),
        lambda base: ending_case(lab, writer, other, base, "complete"),
        lambda base: ending_case(lab, writer, other, base, "cancel"),
        lambda base: control_case(lab, writer, other, base),
    ]
    passed = []
    with lab.port(other) as base:
        check(http(base, "/overview")[0] == 200, "Observer must be healthy")
        if concurrent_only:
            reset(lab)
            concurrent_case(lab, writer, other, base)
            return 0
        for scenario in scenarios:
            reset(lab)
            passed.append(scenario(base))
    print(json.dumps({"acceptance_passed": sum(passed), "acceptance_total": len(passed)}), flush=True)
    return 0 if all(passed) else 1


if __name__ == "__main__":
    import argparse

    parser = argparse.ArgumentParser()
    parser.add_argument("--concurrent-only", action="store_true")
    sys.exit(run(parser.parse_args().concurrent_only))
