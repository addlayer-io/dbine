#!/usr/bin/env python3
"""Tests of notarize_dmg.py, with stand-ins for Apple's tools."""

import json
import tempfile
import unittest
from types import SimpleNamespace

import notarize_dmg as nd

ENV = {"APPLE_ID": "a@example.com", "APPLE_PASSWORD": "pw", "APPLE_TEAM_ID": "TEAM"}


def result(code=0, out="", err=""):
    return SimpleNamespace(returncode=code, stdout=out, stderr=err)


def answer(status, code=0):
    return result(code, json.dumps({"id": "sub-1", "status": status, "message": "m"}))


class Apple:
    """Answers notarytool from a list, and the other tools from `others`."""

    def __init__(self, answers, **others):
        self.answers, self.others, self.calls, self.pauses = list(answers), others, [], []

    def run(self, cmd):
        self.calls.append(cmd)
        if cmd[1] == "notarytool":
            if cmd[2] == "log":
                return result(0, "the binary is not signed")
            return self.answers.pop(0)
        name = cmd[2] if cmd[1] == "stapler" else cmd[0]
        default = result(0, "", "accepted\nsource=Notarized Developer ID") if name == "spctl" else result()
        got = self.others.get(name, default)
        return got.pop(0) if isinstance(got, list) else got

    def sent(self):
        return [c[2] for c in self.calls if c[1] == "notarytool"]


class Notarize(unittest.TestCase):
    def go(self, apple, env=ENV):
        with tempfile.NamedTemporaryFile(suffix=".dmg") as f:
            nd.main([f.name], env, apple.run, apple.pauses.append)

    def fails(self, apple, text, env=ENV):
        with self.assertRaises(SystemExit) as e:
            self.go(apple, env)
        self.assertIn(text, str(e.exception))
        self.assertNotIn("pw", str(e.exception).split())

    def test_accepted_is_stapled_and_checked(self):
        a = Apple([answer("Accepted")])
        self.go(a)
        self.assertEqual([c[2] if c[0] == "xcrun" else c[0] for c in a.calls],
                         ["submit", "staple", "validate", "codesign", "spctl"])

    def test_a_rejected_dmg_ends_at_once_with_apples_log(self):
        a = Apple([answer("Invalid", 1)])
        self.fails(a, "the binary is not signed")
        self.assertEqual(a.sent(), ["submit", "log"])

    def test_a_failed_upload_is_sent_again(self):
        a = Apple([result(1, "", "no network"), answer("Accepted")])
        self.go(a)
        self.assertEqual(a.sent(), ["submit", "submit"])

    def test_an_unanswered_submission_is_waited_for_not_sent_again(self):
        a = Apple([answer("In Progress", 1), answer("Accepted")])
        self.go(a)
        self.assertEqual(a.sent(), ["submit", "wait"])

    def test_no_answer_in_any_try_fails(self):
        a = Apple([result(1)] * nd.TRIES)
        self.fails(a, "didn't accept the DMG in time")
        self.assertEqual(len(a.pauses), nd.TRIES - 1)

    def test_a_late_ticket_is_stapled_again(self):
        a = Apple([answer("Accepted")], staple=[result(65), result()])
        self.go(a)

    def test_no_ticket_fails(self):
        self.fails(Apple([answer("Accepted")], staple=result(65)), "couldn't be stapled")

    def test_gatekeeper_has_the_last_word(self):
        a = Apple([answer("Accepted")], spctl=result(3, "", "rejected\nsource=Unnotarized Developer ID"))
        self.fails(a, "Unnotarized")

    def test_missing_credentials_are_named(self):
        a = Apple([])
        self.fails(a, "APPLE_PASSWORD", {**ENV, "APPLE_PASSWORD": ""})
        self.assertEqual(a.calls, [])


if __name__ == "__main__":
    unittest.main()
