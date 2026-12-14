"""Regression cases for dependencies across Cargo workspace boundaries."""
import unittest

from check_seams import check


def package(name, *deps):
    return {
        "name": name,
        "manifest_path": f"/repo/{name}/Cargo.toml",
        "dependencies": [{"name": dep, "path": f"/repo/{dep}"} for dep in deps],
    }


class ArchitectureTests(unittest.TestCase):
    def setUp(self):
        self.layers = {
            "core": [package("de-api"), package("rabbiz-config", "de-api")],
            "de": [package("de-config", "rabbiz-config")],
            "apps": [package("rabbiz-app-kit", "de-api"), package("notes", "rabbiz-app-kit")],
        }

    def test_new_app_can_use_shared_configuration(self):
        self.layers["apps"].append(package("calendar", "rabbiz-config", "rabbiz-app-kit"))
        self.assertEqual(check(self.layers), 0)

    def test_forbidden_edges(self):
        for layer, source, target in [
            ("core", "de-api", "de-config"),
            ("de", "de-config", "rabbiz-app-kit"),
            ("apps", "notes", "de-config"),
            ("apps", "rabbiz-app-kit", "notes"),
            ("apps", "calendar", "notes"),
        ]:
            with self.subTest(source=source, target=target):
                layers = dict(self.layers)
                layers[layer] = [p for p in layers[layer] if p["name"] != source]
                layers[layer].append(package(source, target))
                with self.assertRaisesRegex(SystemExit, "may not import"):
                    check(layers)

    def test_same_name_different_path(self):
        dep = self.layers["apps"][0]["dependencies"][0]
        dep["path"] = "/repo/duplicate/de-api"
        with self.assertRaisesRegex(SystemExit, "may not import"):
            check(self.layers)


if __name__ == "__main__":
    unittest.main()
