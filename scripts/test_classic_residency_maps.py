import unittest

from bench_maps import thread_activity_delta


class ThreadActivityTests(unittest.TestCase):
    def test_only_stable_identities_are_credited(self):
        first = {
            "threads": {
                (100, 100, 12): ("start-menu", 20, 7, 2),
                (100, 104, 13): ("tray", 10, 4, 0),
                (100, 105, 15): ("broken", 6, 10, 4),
            },
            "unreadable": 1,
        }
        second = {
            "threads": {
                (100, 100, 12): ("start-menu", 22, 10, 3),
                (100, 104, 17): ("tray", 1, 0, 0),
                (100, 105, 15): ("broken", 2, 10, 4),
            },
            "unreadable": 0,
        }
        r = thread_activity_delta(first, second)
        self.assertEqual(list(r["by_thread_name"]), ["start-menu"])
        self.assertEqual(r["by_thread_name"]["start-menu"], {
            "threads": 1, "cpu_ticks": 2, "voluntary_switches": 3, "forced_switches": 1,
        })
        self.assertEqual((r["starts"], r["exits"], r["identity_rejected"]), (1, 1, 1))
        self.assertEqual((r["unreadable_at_start"], r["unreadable_at_end"]), (1, 0))


if __name__ == "__main__":
    unittest.main()
