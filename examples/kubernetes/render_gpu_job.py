"""Render a single-pod GPU Job as Kubernetes-compatible JSON from the environment."""

import json
import os
import re
import sys
from uuid import UUID


def required(name):
    value = os.environ.get(name, "").strip()
    if not value:
        raise ValueError(f"{name} is required")
    return value


def integer(name, lower, upper, default=None):
    try:
        value = int(os.environ[name]) if name in os.environ else default
    except ValueError:
        value = None
    if value is None or not lower <= value <= upper:
        raise ValueError(f"{name} must be an integer between {lower} and {upper}")
    return value


def render():
    name = required("JOB_NAME")
    namespace = required("JOB_NAMESPACE")
    for field, value in [("JOB_NAME", name), ("JOB_NAMESPACE", namespace)]:
        if not re.fullmatch(r"[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?", value):
            raise ValueError(f"{field} must be a DNS label")
    try:
        task_id = str(UUID(required("JOB_TASK_ID")))
    except ValueError as error:
        raise ValueError("JOB_TASK_ID must be a UUID") from error
    resource = required("JOB_GPU_RESOURCE")
    if not re.fullmatch(r"[a-z0-9][a-z0-9.-]*/[A-Za-z0-9][A-Za-z0-9_.-]*", resource):
        raise ValueError("JOB_GPU_RESOURCE must be a qualified extended resource")
    resources = {resource: integer("JOB_GPU_COUNT", 1, 32767)}
    container = {
        "name": "workload",
        "image": required("JOB_IMAGE"),
        "resources": {"requests": resources, "limits": resources},
    }
    if "JOB_COMMAND_JSON" in os.environ:
        try:
            command = json.loads(os.environ["JOB_COMMAND_JSON"])
        except json.JSONDecodeError:
            command = None
        if not isinstance(command, list) or not command or not all(isinstance(part, str) for part in command):
            raise ValueError("JOB_COMMAND_JSON must be a non-empty array of strings")
        container["command"] = command
    labels = {"mini-ai-platform/task-id": task_id}
    return {
        "apiVersion": "batch/v1",
        "kind": "Job",
        "metadata": {"name": name, "namespace": namespace, "labels": labels},
        "spec": {
            "parallelism": 1, "completions": 1,
            "backoffLimit": integer("JOB_BACKOFF_LIMIT", 0, 2**31 - 1, default=0),
            "template": {
                "metadata": {"labels": labels},
                "spec": {
                    "restartPolicy": "Never", "automountServiceAccountToken": False,
                    "containers": [container],
                },
            },
        },
    }


if __name__ == "__main__":
    try:
        print(json.dumps(render(), indent=2))
    except ValueError as error:
        sys.exit(str(error))
