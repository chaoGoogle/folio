import unittest

from scripts.pp_structure_worker import resolve_runtime_device, should_fallback_to_cpu


class RuntimeDeviceTests(unittest.TestCase):
    def test_explicit_gpu_requires_cuda(self):
        with self.assertRaisesRegex(RuntimeError, "CUDA driver missing"):
            resolve_runtime_device("gpu", False, "CUDA driver missing")
        self.assertEqual(resolve_runtime_device("gpu", True)[0], "gpu:0")

    def test_auto_mode_uses_cpu_only_when_cuda_is_unavailable(self):
        self.assertEqual(resolve_runtime_device("auto", False)[0], "cpu")
        self.assertEqual(resolve_runtime_device("auto", True)[0], "gpu:0")
        self.assertTrue(should_fallback_to_cpu("auto", "gpu:0"))
        self.assertFalse(should_fallback_to_cpu("gpu", "gpu:0"))
        self.assertFalse(should_fallback_to_cpu("cpu", "cpu"))


if __name__ == "__main__":
    unittest.main()
