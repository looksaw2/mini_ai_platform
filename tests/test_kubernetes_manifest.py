import unittest
from pathlib import Path
from uuid import UUID

import yaml


class KubernetesManifest(unittest.TestCase):
    def test_single_pod_job_contract(self):
        job = yaml.safe_load(Path("examples/kubernetes/gpu-job.yaml").read_text())
        self.assertEqual((job["apiVersion"], job["kind"]), ("batch/v1", "Job"))
        spec = job["spec"]
        self.assertEqual((spec["completions"], spec["parallelism"], spec["backoffLimit"]), (1, 1, 0))
        template = spec["template"]
        self.assertEqual(template["spec"]["restartPolicy"], "Never")
        self.assertEqual(len(template["spec"]["containers"]), 1)
        label = "mini-ai-platform/task-id"
        task_id = job["metadata"]["labels"][label]
        self.assertEqual(str(UUID(task_id)), task_id)
        self.assertEqual(template["metadata"]["labels"][label], task_id)
        self.assertNotIn("nodeName", template["spec"])

    def test_gpu_request_fits_one_pod(self):
        job = yaml.safe_load(Path("examples/kubernetes/gpu-job.yaml").read_text())
        container, = job["spec"]["template"]["spec"]["containers"]
        resources = container["resources"]
        self.assertEqual(resources["limits"]["nvidia.com/gpu"], 2)
        request = resources.get("requests", {}).get("nvidia.com/gpu", 2)
        self.assertEqual(request, 2)


if __name__ == "__main__":
    unittest.main()
