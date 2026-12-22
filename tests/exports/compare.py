"""compare.py REFERENCE OUTPUT LEFT-OUT: names of REFERENCE that OUTPUT
lacks, but for those in LEFT-OUT, which must really be missing."""
import re
import sys


def read(path):
    modules = {}
    for line in open(path, encoding="utf-8"):
        m = re.match(r"(\([^)]*\)) (.*)", line)
        if m and not line.startswith("#"):
            modules[m[1]] = set(m[2].split()) if "DOES NOT LOAD" not in line else None
    return modules


reference, output, left_out = map(read, sys.argv[1:])
bad = 0
for module, names in reference.items():
    if names is None:
        continue  # a file Guile includes, no module
    here = output.get(module)
    if here is None:
        print(f"FAIL {module} does not load")
        bad += 1
        continue
    missing, known = names - here, left_out.get(module, set())
    if missing != known:
        print(f"FAIL {module}: missing {sorted(missing - known)}, listed as left out but there {sorted(known - missing)}")
        bad += 1
print(f"{len(reference)} modules, {bad} differ")
sys.exit(bad != 0)
