"""Synthetic checks for account-level journal quotas."""
from contextlib import closing
import json
from pathlib import Path
import sqlite3
import tempfile
import unittest

from disk_watch import snapshot


class JournalQuota(unittest.TestCase):
    def test_limit_is_applied_to_each_account(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "quota.lock").touch()
            with closing(sqlite3.connect(root / "state.db")) as db, db:
                db.executescript("""
                    CREATE TABLE journal(account_id INTEGER);
                    CREATE VIEW journal_read AS SELECT * FROM journal;
                    INSERT INTO journal VALUES(1),(2);
                """)
            config = root / "config.json"
            config.write_text(json.dumps({"sync": {"journal_limit": 1}}))
            sample = snapshot(root)
            self.assertEqual(sample["unexpected_file_count"], 0)
            self.assertEqual(sample["journal_rows"], 2)
            self.assertFalse(sample["journal_over_quota"])
            with closing(sqlite3.connect(root / "state.db")) as db, db:
                db.execute("INSERT INTO journal VALUES(1)")
            self.assertTrue(snapshot(root)["journal_over_quota"])
            config.write_text("{}")
            self.assertFalse(snapshot(root)["journal_over_quota"])


if __name__ == "__main__":
    unittest.main()
