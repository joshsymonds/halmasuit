import unittest

from unlock import check_turn


class UnlockTurn(unittest.TestCase):
    def test_gradual_turn_with_noise(self):
        check_turn(list(enumerate([0.2, 0.1, 6, 9, 18, 17, 23])))

    def test_one_stale_frame_during_an_otherwise_good_turn(self):
        with self.assertRaisesRegex(ValueError, "reversed"):
            check_turn(list(enumerate([0.1, 27.6, 0.0, 6, 10, 20])))

    def test_wrong_or_incomplete_sequence(self):
        for trace in ([], [25, 25], [0, 1, 0], [0, 24], [0, 7, 6]):
            with self.subTest(trace=trace), self.assertRaises(ValueError):
                check_turn(list(enumerate(trace)))
