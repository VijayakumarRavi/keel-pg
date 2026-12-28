"""Exercise promotion with a disposable in-memory registry."""
import subprocess
import unittest
from unittest.mock import patch

from scripts import release


class Promotion(unittest.TestCase):
    def setUp(self):
        self.before = {"pg:18": "pg@old", "pg:latest": "pg@old"}
        self.tags = self.before.copy()
        self.updates = dict.fromkeys(self.tags, "pg@new")

    def registry(self, command, **kwargs):
        tag, source = command[-2:]
        self.tags[tag] = source
        return subprocess.CompletedProcess(command, 0)

    def test_promotes_same_digest(self):
        with patch.object(release, "digest", self.tags.get), patch.object(
            subprocess, "run", self.registry
        ):
            release.promote(self.updates)
        self.assertEqual(self.tags, self.updates)

    def test_partial_promotion_rolls_back_both_tags(self):
        def fail_after_write(command, **kwargs):
            result = self.registry(command, **kwargs)
            if list(command[-2:]) == ["pg:latest", "pg@new"]:
                raise subprocess.CalledProcessError(1, command)
            return result

        with patch.object(release, "digest", self.tags.get), patch.object(
            subprocess, "run", fail_after_write
        ), self.assertRaises(subprocess.CalledProcessError):
            release.promote(self.updates)
        self.assertEqual(self.tags, self.before)
