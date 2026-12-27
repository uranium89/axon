import unittest
from check_osv import collect


class OSVTests(unittest.TestCase):
    def test_empty_complete_result(self):
        self.assertEqual(collect([("a","1"),("b","2")],lambda q: {"results":[{},{}]}),[])

    def test_pagination_and_package_association(self):
        def api(q):
            self.assertEqual(q[0]["package"],{"name":"a","ecosystem":"crates.io"})
            if q[0].get("page_token"):
                self.assertEqual(q[0]["page_token"],"next")
                return {"results":[{"vulns":[{"id":"OSV-2"}]}]}
            return {"results":[{"vulns":[{"id":"OSV-1"}],"next_page_token":"next"},{}]}
        self.assertEqual([(r["package"],r["id"]) for r in collect([("a","1"),("b","2")],api)],
                         [("a","OSV-1"),("a","OSV-2")])

    def test_missing_malformed_or_loop_fails(self):
        for response in [{"results":[]},{"results":[{"vulns":"bad"}]},
                         {"results":[{"next_page_token":"loop"}]}]:
            with self.assertRaises(ValueError):
                collect([("a","1")],lambda q:response)
