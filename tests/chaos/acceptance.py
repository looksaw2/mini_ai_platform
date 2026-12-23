"""Run the Mini AI acceptance scenarios against the isolated kind cluster."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
import json
from pathlib import Path
import re
import select
import subprocess
import time
from urllib.error import HTTPError, URLError
from urllib.request import Request, urlopen


def check(condition, detail):
    if not condition:
        raise AssertionError(detail)


def wait(description, probe, seconds=75):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        value = probe()
        if value:
            return value
        time.sleep(0.5)
    raise AssertionError(f"Timed out: {description}")


class Lab:
    def __init__(self, kubectl, context, namespace):
        self.command = [kubectl, "--context", context, "-n", namespace]
        self.ns = namespace

    def k(self, *args, data=None):
        result = subprocess.run(self.command + list(args), input=data,
                                text=True, capture_output=True, timeout=90)
        if result.returncode != 0:
            raise RuntimeError(
                f"kubectl {args!r} failed ({result.returncode}): {result.stderr.strip()}"
            )
        return result.stdout

    def get(self, *args):
        return json.loads(self.k("get", *args, "-o", "json"))

    def pods(self):
        return {p["metadata"]["name"]: p["metadata"]["uid"]
                for p in self.get("pod", "-l", "app=chaos-api")["items"]
                if not p["metadata"].get("deletionTimestamp")
                and any(c["type"] == "Ready" and c["status"] == "True"
                        for c in p.get("status", {}).get("conditions", []))}

    @contextmanager
    def port(self, pod):
        process = subprocess.Popen(self.command + ["port-forward", f"pod/{pod}", ":8080"],
                                   stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        try:
            if not select.select([process.stdout], [], [], 15)[0]:
                raise AssertionError(f"Port forward did not start: {pod}")
            line = process.stdout.readline()
            match = re.search(r"Forwarding from 127\.0\.0\.1:(\d+)", line)
            check(match, line)
            yield f"http://127.0.0.1:{match[1]}/api/v1"
        finally:
            process.terminate()
            process.wait(timeout=10)
            process.stdout.close()

    def rows(self):
        result = self.k("exec", "deploy/postgres", "--", "psql", "-U", "postgres", "-d",
                        "postgres", "-tAc", """
          SELECT COALESCE(json_agg(row ORDER BY row.queue_seq), '[]')
          FROM (SELECT id, name, gpu_count, queue_seq, status, assigned_node_id
                FROM public.tasks) row""")
        return json.loads(result)

    def fault(self, filename, **overrides):
        spec = json.loads(Path(__file__).with_name(filename).read_text())
        spec["metadata"]["namespace"] = self.ns
        spec["spec"].update(overrides)
        self.k("create", "-f", "-", data=json.dumps(spec))
        return spec["kind"].lower(), spec["metadata"]["name"]

    def injected(self, fault):
        obj = self.get(*fault)
        return next((c for c in obj.get("status", {}).get("conditions", [])
                     if c["type"] == "AllInjected" and c["status"] == "True"), None)


def http(base, path, body=None, post=False):
    headers = {"Content-Type": "application/json"}
    data = json.dumps(body).encode() if body is not None else None
    req = Request(base + path, data, headers, method="POST" if post else "GET")
    try:
        with urlopen(req, timeout=3) as res:
            return res.status, json.load(res)
    except HTTPError as error:
        return error.code, error.read().decode()
    except (TimeoutError, URLError, ConnectionError):
        return None, None


def submit(base, name, count):
    code, response = http(base, "/tasks", {"name": name, "gpu_count": count}, post=True)
    check(code == 201, (name, code, response))
    return response["task"]


def snapshot(base, rows, occupancy):
    code, state = http(base, "/overview")
    check(code == 200, (code, state))
    tasks = state["tasks"]
    check(len({t["id"] for t in tasks}) == len(tasks), tasks)
    expected = [{**{k: row[k] for k in ("id", "name", "status", "gpu_count")},
                 "current_node": row["assigned_node_id"] if row["status"] == "RUNNING" else None}
                for row in rows]
    stable_fields = ("id", "name", "status", "gpu_count", "current_node")
    projected = [{field: task.get(field) for field in stable_fields} for task in tasks]
    check(projected == expected, (projected, expected))
    totals = {"node-a": 4, "node-b": 2}
    measured = dict.fromkeys(totals, 0)
    for task in tasks:
        if task["status"] == "RUNNING":
            measured[task["current_node"]] += task["gpu_count"]
    check(measured == occupancy, measured)
    check({n["name"]: (n["total"], n["allocated"], n["free"]) for n in state["nodes"]}
          == {name: (total, measured[name], total - measured[name]) for name, total in totals.items()}, state)
    check(all(measured[n] <= totals[n] for n in totals), measured)
    return state


def check_kubernetes_scheduling(lab):
    def probe(name, worker, cards):
        manifest = {
            "apiVersion": "v1", "kind": "Pod",
            "metadata": {"name": name, "namespace": lab.ns},
            "spec": {
                "restartPolicy": "Never", "nodeSelector": {"chaos-gpu-node": worker},
                "containers": [{
                    "name": "probe", "image": "postgres:17-alpine", "command": ["/bin/true"],
                    "resources": {"limits": {"example.com/mock-gpu": cards}},
                }],
            },
        }
        lab.k("create", "-f", "-", data=json.dumps(manifest))

    def scheduled(name):
        return next((c for c in lab.get("pod", name)["status"].get("conditions", [])
                     if c["type"] == "PodScheduled"), {})

    fixtures = [("mock-gpu-a", "node-a", 4), ("mock-gpu-b", "node-b", 2),
                ("mock-gpu-b-too-large", "node-b", 3)]
    created = []
    try:
        for name, worker, cards in fixtures:
            probe(name, worker, cards)
            created.append(name)
        for name, _, _ in fixtures[:2]:
            wait(f"{name} scheduled and completed",
                 lambda: lab.get("pod", name)["status"]["phase"] == "Succeeded")
        blocked = wait("worker B rejects a request for 3 mock GPUs",
                       lambda: cond if (cond := scheduled("mock-gpu-b-too-large")).get("status") == "False"
                       and "Insufficient example.com/mock-gpu" in cond.get("message", "") else None)
        print(f"Kubernetes scheduler: 4 on A and 2 on B completed; 3 on B Pending ({blocked['reason']})",
              flush=True)
    finally:
        for name in created:
            lab.k("delete", "pod", name, "--wait=true", "--timeout=25s")


def run(lab):
    nodes = lab.get("nodes")["items"]
    cards = {n["metadata"].get("labels", {}).get("chaos-gpu-node"):
             n["status"]["allocatable"].get("example.com/mock-gpu") for n in nodes}
    check(cards.get("node-a") == "4" and cards.get("node-b") == "2", cards)
    print(f"kind worker allocatable: A={cards['node-a']} B={cards['node-b']}", flush=True)
    check_kubernetes_scheduling(lab)
    before_pods = wait("two API Pods ready", lambda: p if len(p := lab.pods()) == 2 else None)
    victim, survivor = sorted(before_pods)
    check(not lab.rows(), "Acceptance requires a fresh PostgreSQL fixture")
    with lab.port(survivor) as original_url:
        a = submit(original_url, "chaos-original-a", 4)["id"]
        submit(original_url, "chaos-original-b", 1)
        queued = submit(original_url, "chaos-queued", 4)["id"]
        baseline = lab.rows()
        baseline_state = snapshot(original_url, baseline, {"node-a": 4, "node-b": 1})
        check(baseline_state["tasks"][-1]["status"] == "QUEUED", baseline_state)
        pod = lab.fault("pod-kill.json", selector={"namespaces": [lab.ns], "pods": {lab.ns: [victim]}})
        try:
            wait("PodChaos AllInjected", lambda: lab.injected(pod))
            wait("victim UID gone, replacement ready",
                 lambda: len(p := lab.pods()) == 2 and before_pods[victim] not in p.values())
            check(lab.pods()[survivor] == before_pods[survivor], "Survivor UID changed")
            check(lab.rows() == baseline, "Pod kill changed PostgreSQL rows")
            snapshot(original_url, baseline, {"node-a": 4, "node-b": 1})
            print(f"PodChaos: killed {victim} uid={before_pods[victim]}; survivor served all three tasks", flush=True)
        finally:
            lab.k("delete", *pod, "--wait=true", "--timeout=30s")

        net = lab.fault("postgres-partition.json")
        try:
            wait("NetworkChaos AllInjected", lambda: lab.injected(net))
            code, _ = http(original_url, "/overview")
            check(code is None or code >= 500, f"PostgreSQL partition returned {code}")
            check(lab.rows() == baseline, "Partition changed PostgreSQL rows")
            print(f"NetworkChaos: AllInjected, API read status={code or 'timeout'}, SQL rows unchanged", flush=True)
        finally:
            lab.k("delete", *net, "--wait=true", "--timeout=50s")

        wait("API recovered from PostgreSQL partition", lambda: http(original_url, "/overview")[0] == 200)
        check(lab.rows() == baseline, "Recovery changed PostgreSQL rows")
        snapshot(original_url, baseline, {"node-a": 4, "node-b": 1})
        check(http(original_url, f"/tasks/{a}/complete", post=True)[0] == 200, "Could not release four GPUs")
        replacement = next(name for name in lab.pods() if name != survivor)
        with lab.port(replacement) as second_url, ThreadPoolExecutor(max_workers=2) as executor:
            replies = list(executor.map(lambda entry: submit(*entry, 1),
                                        [(original_url, "chaos-last-1"), (second_url, "chaos-last-2")]))
        rows = lab.rows()
        state = snapshot(original_url, rows, {"node-a": 4, "node-b": 2})
        by_id = {task["id"]: task for task in state["tasks"]}
        check(set(by_id) == {r["id"] for r in baseline} | {r["id"] for r in replies}, by_id)
        check(by_id[a]["status"] == "COMPLETED" and by_id[queued]["current_node"] == "node-a", by_id)
        check(sorted(by_id[r["id"]]["status"] for r in replies) == ["QUEUED", "RUNNING"], replies)
        print("Recovery: all five IDs retained; queued 4-GPU task backfilled A; last B card won once; A=4/4 B=2/2", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--kubectl", default="kubectl")
    parser.add_argument("--context", required=True)
    parser.add_argument("--namespace", default="mini-ai-chaos")
    args = parser.parse_args()
    run(Lab(args.kubectl, args.context, args.namespace))
