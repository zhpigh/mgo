# Phase 1 goals: documentation check (2026-12-08)

Base HEAD: `fbc04c77088912141470e498a9bab72b9f06b0b1`, dirty worktree. Reviewed checklist SHA-256: `27431c500db685b4400f323382f1e72abbfc8c6ab0cd3103d693c56b00b2df65` (`shasum -a 256 docs/phase1-goals.md`). Python 3.11.9, Git 2.50.1 (Apple Git-155), just 1.59.0. This is evidence about the documentation, not about a device.

- Compared the checklist in order to the six expected sets (desktop diagonal, desktop × phone, phone diagonal, phone × desktop, desktop × desktop, phone × phone). All 42 IDs and all 42 controller/target/topology tuples were unique and matched; exactly B1, B2, B4 and B5 were P0. Zero boxes were checked. The recorded scratch macOS input and fake-ADB/compile paths do not include a complete authorized human/AI run for their respective rows.
- Resolved 19 local Markdown link destinations across `README.md`, `docs/product.md` and `docs/phase1-goals.md`, including the checklist’s evidence reference and linked section anchors. All resolved.
- `python3 scripts/check_docs.py`: passed. `git diff --check -- README.md docs/product.md`: passed. `git diff --no-index --check /dev/null docs/phase1-goals.md`: no whitespace diagnostics (no-index exit 1 denotes a new file).
- `just check`: stopped at `python3 scripts/check_disk.py` (exit 2: `set MGO_TASK_BUDGET_MIB from measured artifact/temp peak plus expected growth`). No budget supplied or invented; no heavy stages or physical device tests ran.

To repeat the ordered direction and priority checks from the repository root:

```sh
python3 -c 'from itertools import product
from pathlib import Path
import re
desk = ("macOS", "Windows", "Linux"); phone = ("Android", "iOS (iPhone)", "HarmonyOS")
rows = re.findall(r"^- \[([ x])\] ([A-F][1-9]) (.+?) → (.+?) — (.+)$", Path("docs/phase1-goals.md").read_text(), re.M)
expected = []
for g, pairs in zip("ABCDEF", (zip(desk,desk), product(desk,phone), zip(phone,phone), product(phone,desk), product(desk,desk), product(phone,phone))):
    for n, (src,dst) in enumerate(pairs,1):
        if src == dst:
            which = "same" if g in "AC" else "second"
            kind = "computer" if src in desk else "phone"
            dst += f" ({which} {kind})"
        expected.append((f"{g}{n}", src, dst))
assert [(k,s,t.removesuffix(" **(P0)**")) for _,k,s,t,_ in rows] == expected
assert [k for _,k,_,t,_ in rows if t.endswith(" **(P0)**")] == ["B1","B2","B4","B5"]
print(len(rows), "directions; checked:", sum(box == "x" for box,*_ in rows))'
```
