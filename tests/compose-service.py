"""Run with python3 tests/compose-service.py. No Docker socket or network access."""
from pathlib import Path
import runpy
import sys
import unittest
from unittest.mock import patch

bridge = runpy.run_path(str(Path(__file__).resolve().parents[1] / "scripts/compose-service.py"))
main = bridge["main"]
identity = "b" * 64


class BridgeTests(unittest.TestCase):
    def test_unavailable_or_ambiguous_status_never_starts(self):
        for result in (ConnectionError(), [], [{"Id": identity}, {"Id": "a" * 64}]):
            with self.subTest(result=result), patch.object(sys, "argv", ["bridge", "run", "demo", "rabbitmq"]), \
                    patch.dict(main.__globals__, {"request": self.unknown(result)}), patch("signal.signal"):
                with self.assertRaises((ConnectionError, ValueError)):
                    main()

    def unknown(self, result):
        def query(path, *, mutate=False):
            self.assertFalse(mutate)
            if isinstance(result, Exception):
                raise result
            return result
        return query

    def test_changed_start_time_never_stops(self):
        observations = iter([(identity, "old", False), (identity, "owned", True), (identity, "restarted", True)])
        calls = []
        with patch.object(sys, "argv", ["bridge", "run", "demo", "rabbitmq"]), \
                patch.dict(main.__globals__, {
                    "observe": lambda *_: next(observations),
                    "request": lambda path, **_: calls.append(path),
                }), patch("signal.signal"), patch("threading.Event.wait"):
            with self.assertRaises(ValueError):
                main()
        self.assertEqual(calls, [identity + "/start"])

    def test_already_running_is_not_a_start_receipt(self):
        with patch.object(bridge["LocalDocker"], "request"), \
                patch.object(bridge["LocalDocker"], "getresponse") as response:
            response.return_value.status = 304
            with self.assertRaises(ValueError):
                bridge["request"](identity + "/start", mutate=True)


if __name__ == "__main__":
    unittest.main()
