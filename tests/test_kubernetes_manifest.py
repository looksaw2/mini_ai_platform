import json
import subprocess
import sys
import unittest
from uuid import UUID


class KubernetesManifest(unittest.TestCase):
    env = {
        "JOB_NAME": "custom-probe",
        "JOB_NAMESPACE": "custom-gpu",
        "JOB_TASK_ID": "bd3ce135-89e4-4d40-ae69-517ad3db9472",
        "JOB_GPU_RESOURCE": "example.test/accelerator",
        "JOB_GPU_COUNT": "7",
        "JOB_IMAGE": "registry.example.test/workload:test",
        "JOB_BACKOFF_LIMIT": "3",
        "JOB_COMMAND_JSON": '["probe", "--list"]',
    }

    def run_manifest(self, env):
        return subprocess.run(
            [sys.executable, "examples/kubernetes/render_gpu_job.py"],
            env=env, capture_output=True, text=True,
        )

    def test_single_pod_job_contract(self):
        result = self.run_manifest(self.env)
        self.assertEqual(result.returncode, 0, result.stderr)
        job = json.loads(result.stdout)
        self.assertEqual((job["apiVersion"], job["kind"]), ("batch/v1", "Job"))
        self.assertEqual(job["metadata"]["namespace"], self.env["JOB_NAMESPACE"])
        self.assertEqual(job["metadata"]["name"], self.env["JOB_NAME"])
        spec = job["spec"]
        self.assertEqual((spec["completions"], spec["parallelism"], spec["backoffLimit"]), (1, 1, 3))
        template = spec["template"]
        self.assertEqual(template["spec"]["restartPolicy"], "Never")
        self.assertFalse(template["spec"]["automountServiceAccountToken"])
        label = "mini-ai-platform/task-id"
        task_id = job["metadata"]["labels"][label]
        self.assertEqual(str(UUID(task_id)), task_id)
        self.assertEqual(template["metadata"]["labels"][label], task_id)
        self.assertNotIn("nodeName", template["spec"])
        container, = template["spec"]["containers"]
        self.assertEqual(container["image"], self.env["JOB_IMAGE"])
        self.assertEqual(container["command"], json.loads(self.env["JOB_COMMAND_JSON"]))
        resources = {self.env["JOB_GPU_RESOURCE"]: 7}
        self.assertEqual(container["resources"], {"requests": resources, "limits": resources})

    def test_missing_or_invalid_environment_fails_without_manifest(self):
        for key in ["JOB_IMAGE", "JOB_GPU_COUNT"]:
            with self.subTest(key=key):
                env = {**self.env, key: ""}
                result = self.run_manifest(env)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(key, result.stderr)
                self.assertEqual(result.stdout, "")


if __name__ == "__main__":
    unittest.main()
