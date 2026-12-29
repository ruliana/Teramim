"""Whose code does the service of this machine read out of memory? By place of the program file. Prints code KiB resident / all, half a second after the start, and what else is resident: memory of its own, and each file."""
import os, re, subprocess, sys, time

def look(pid):
    code, files, own, name = {}, {}, 0, None
    for line in open(f"/proc/{pid}/smaps"):
        if m := re.match(r"[0-9a-f]+-[0-9a-f]+ (\S+) \S+ \S+ \d+ *(/.*)?", line): name, runs = m[2] and os.path.basename(m[2]), m[1] == "r-xp"
        elif line.startswith("Size:") and name and runs: code.setdefault(name, [0, 0])[1] += int(line.split()[1])
        elif line.startswith("Rss:"):
            rss = int(line.split()[1])
            if name and runs: code[name][0] += rss
            if name: files[name] = files.get(name, 0) + rss
        elif line.startswith("Anonymous:"):
            own += int(line.split()[1])
            if name: files[name] -= int(line.split()[1])
    return {n: f"{a}/{b}" for n, (a, b) in code.items()}, own, {n: k for n, k in sorted(files.items(), key=lambda e: -e[1]) if k > 100}

for command in sys.argv[1:]:
    for _ in range(3):
        p = subprocess.Popen(command.split(" ", 2), stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        time.sleep(0.6)
        try:
            code, own, files = look(p.pid)
            print(f"{command[:44]:44} code {code}\n{'':44} own {own}, files {files}", flush=True)
        except OSError as e: print(command, e)
        p.kill(); p.wait()
