"""Every global name the load and drill harnesses read is defined: an import dropped in a refactor
(`secrets` in run.py, found only by a live run) fails here instead.

Each file is compiled, not imported. A function reads a module global with LOAD_GLOBAL; module and
class bodies read with LOAD_NAME (a class body may also read its own names). A name counts as defined
when the module binds it at top level (import, def, class, assignment, for, with, except), when a
function declares it `global` and assigns it, or when it is a builtin.

Attribute chains into the trees' own modules are checked the same way: these harnesses load each other
by file (`guard = load("metrilark_load_guard", HERE / "guard.py")`, or `sys.modules["metrilark_load_guard"]`
after such a load), so `guard.check_disk` read through a global `guard` must be a top-level binding of
guard.py. A renamed or moved helper fails here, not when a live run reaches it.
"""
from __future__ import annotations

import ast
import builtins
import dis
import inspect
import unittest
from pathlib import Path
from types import CodeType

ROOT = Path(__file__).resolve().parents[2]
CHECKED = (ROOT / "tests/load", ROOT / "tests/chaos", ROOT / "scripts/dev", ROOT / "scripts/ci")
MODULE_NAMES = {"__name__", "__file__", "__doc__", "__spec__", "__loader__", "__package__", "__builtins__",
                "__annotations__", "__path__", "__cached__", "__dict__", "__debug__"}
READS = {"LOAD_GLOBAL", "LOAD_NAME", "LOAD_FROM_DICT_OR_GLOBALS"}
STORES = {"STORE_NAME", "STORE_GLOBAL", "IMPORT_NAME", "DELETE_NAME", "DELETE_GLOBAL"}


def code_objects(code: CodeType):
    yield code
    for constant in code.co_consts:
        if isinstance(constant, CodeType):
            yield from code_objects(constant)


def names(code: CodeType, opnames: set[str]) -> set[str]:
    return {instruction.argval for instruction in dis.get_instructions(code) if instruction.opname in opnames}


def bound_at_top(module: CodeType) -> set[str]:
    bound = names(module, {"STORE_NAME", "STORE_GLOBAL", "DELETE_NAME"})
    for code in code_objects(module):
        bound |= names(code, {"STORE_GLOBAL"})
    return bound


def undefined(path: Path) -> list[str]:
    module = compile(path.read_text(), str(path), "exec")
    defined = bound_at_top(module) | set(dir(builtins)) | MODULE_NAMES
    missing = set()
    for code in code_objects(module):
        reads = names(code, READS)
        if code is not module and not code.co_flags & inspect.CO_OPTIMIZED:
            reads -= names(code, {"STORE_NAME"})  # a class body reading its own attributes
        missing |= reads - defined
    return sorted(missing)


def harness_files() -> list[Path]:
    return sorted(path for folder in CHECKED for path in folder.glob("*.py"))


def loaded_file(call: ast.Call, path: Path) -> tuple[str | None, Path] | None:
    """`load("name", <dir> / "file.py")`: the module name and the file it loads, if the file is in the trees."""
    if ast.unparse(call.func).endswith("spec_from_file_location"):
        return None  # a spec, not the module
    strings = [node.value for node in ast.walk(call) if isinstance(node, ast.Constant) and isinstance(node.value, str)]
    files = [value for value in strings if value.endswith(".py")]
    if not files:
        return None
    for candidate in (path.parent / files[-1], ROOT / files[-1], *(folder / files[-1] for folder in CHECKED)):
        if candidate.is_file():
            name = strings[0] if strings[0] != files[-1] else None
            return name, candidate.resolve()
    return None


def registry(files: list[Path]) -> dict[str, Path]:
    """Module name → file, from every `load("name", ... / "file.py")` call in the trees."""
    found = {}
    for path in files:
        for node in ast.walk(ast.parse(path.read_text())):
            if isinstance(node, ast.Call) and (loaded := loaded_file(node, path)) and loaded[0]:
                found[loaded[0]] = loaded[1]
    return found


def module_globals(path: Path, modules: dict[str, Path]) -> dict[str, Path]:
    """Top-level names bound to a module of the trees: by a load call or by sys.modules[<its name>]."""
    bound = {}
    for node in ast.parse(path.read_text()).body:
        if not (isinstance(node, ast.Assign) and len(node.targets) == 1 and isinstance(node.targets[0], ast.Name)):
            continue
        value = node.value
        if isinstance(value, ast.Call) and (loaded := loaded_file(value, path)):
            bound[node.targets[0].id] = loaded[1]
        elif (isinstance(value, ast.Subscript) and ast.unparse(value.value) == "sys.modules"
              and isinstance(value.slice, ast.Constant) and value.slice.value in modules):
            bound[node.targets[0].id] = modules[value.slice.value]
    return bound


def global_attributes(module: CodeType, aliases: set[str]) -> set[tuple[str, str]]:
    """(alias, attribute) for every `alias.attribute` read through a global or module-level alias."""
    reads = set()
    for code in code_objects(module):
        instructions = list(dis.get_instructions(code))
        for first, second in zip(instructions, instructions[1:]):
            if first.opname in READS and first.argval in aliases and second.opname == "LOAD_ATTR":
                reads.add((first.argval, second.argval))
    return reads


def undefined_attributes(path: Path, modules: dict[str, Path]) -> list[str]:
    aliases = module_globals(path, modules)
    if not aliases:
        return []
    exported = {target: bound_at_top(compile(target.read_text(), str(target), "exec")) | MODULE_NAMES
                for target in set(aliases.values())}
    module = compile(path.read_text(), str(path), "exec")
    return sorted(f"{alias}.{attribute}" for alias, attribute in global_attributes(module, set(aliases))
                  if attribute not in exported[aliases[alias]])


class UndefinedNames(unittest.TestCase):
    def test_every_harness_and_helper_module_defines_what_it_reads(self) -> None:
        files = harness_files()
        self.assertGreater(len(files), 20)
        found = {str(path.relative_to(ROOT)): missing for path in files if (missing := undefined(path))}
        self.assertEqual(found, {})

    def test_every_attribute_read_from_a_module_of_the_trees_exists_there(self) -> None:
        files = harness_files()
        modules = registry(files)
        self.assertIn("metrilark_load_guard", modules)
        checked = [path for path in files if module_globals(path, modules)]
        self.assertGreater(len(checked), 10, "the files that load another module of the trees")
        found = {str(path.relative_to(ROOT)): missing for path in checked
                 if (missing := undefined_attributes(path, modules))}
        self.assertEqual(found, {})

    def test_the_attribute_check_finds_a_renamed_helper(self) -> None:
        folder = ROOT / "tests/load"
        source = ('import sys\nfrom pathlib import Path\nHERE = Path(__file__).parent\n'
                  'guard = load("metrilark_load_guard", HERE / "guard.py")\n'
                  'peak = sys.modules["metrilark_load_peak"]\n'
                  'def check():\n    guard.check_disk(HERE)\n    return guard.check_disk_space(HERE), peak.nothing_here\n'
                  'def shadowed(guard):\n    return guard.anything\n')
        module = compile(source, str(folder / "probe.py"), "exec")
        reads = global_attributes(module, {"guard", "peak"})
        self.assertEqual(reads, {("guard", "check_disk"), ("guard", "check_disk_space"), ("peak", "nothing_here")},
                         "a parameter that shadows the alias is not followed")
        guard_names = bound_at_top(compile((folder / "guard.py").read_text(), "guard.py", "exec"))
        self.assertIn("check_disk", guard_names)
        self.assertNotIn("check_disk_space", guard_names)

    def test_the_check_finds_a_dropped_import(self) -> None:
        source = "import time\n\ndef suffix():\n    return f'{time.time()}-{secrets.token_hex(2)}'\n"
        path = Path(self.id().replace(".", "_") + ".py")
        module = compile(source, str(path), "exec")
        defined = bound_at_top(module) | set(dir(builtins))
        reads = set().union(*(names(code, READS) for code in code_objects(module)))
        self.assertEqual(reads - defined, {"secrets"})


if __name__ == "__main__":
    unittest.main()
