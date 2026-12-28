"""Who maps the whole code of a program that runs: the kernel, or another process that reads its memory?"""
import os, re, subprocess, sys, time

def stat():
    out = {}
    for p in os.listdir("/proc"):
        if p.isdigit():
            try:
                s = open(f"/proc/{p}/stat").read(); f = s[s.rindex(")") + 2:].split()
                out[int(p)] = (s[s.index("(") + 1:s.rindex(")")], int(f[7]), int(f[9]), (int(f[11]) + int(f[12])))
            except (OSError, ValueError): pass
    return out

def text(pid):
    """(KiB of code of the program file that are mapped, of all)"""
    size = rss = 0; mine = False
    try:
        exe = os.readlink(f"/proc/{pid}/exe")
        for line in open(f"/proc/{pid}/smaps"):
            if m := re.match(r"[0-9a-f]+-[0-9a-f]+ (\S+) \S+ \S+ \d+ *(.*)", line): mine = m[1] == "r-xp" and m[2] == exe
            elif mine and line.startswith("Size:"): size += int(line.split()[1])
            elif mine and line.startswith("Rss:"): rss += int(line.split()[1])
        return rss, size
    except OSError: return None

print(subprocess.run("ps -eo pid,ppid,user,etimes,args --sort=pid | grep -v '\\[' | cut -c1-170", shell=True, capture_output=True, text=True).stdout)
before = stat()
programs = {"tera": [sys.argv[1], "-c", "(sleep 1)"], "python": [sys.executable, "-c", "import time; time.sleep(1)"], "sleep": ["sleep", "1"],
            "bash": ["bash", "-c", "read -t 1 < <(sleep 2)"], "tera busy": [sys.argv[1], "-c", "(define (busy n) (if (> n 0) (busy (- n 1)))) (busy 300000000)"]}
for name, command in programs.items():
    for turn in range(4):
        p = subprocess.Popen(command, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL); start = time.time(); seen = []
        while time.time() - start < 0.8 and p.poll() is None:
            t = text(p.pid)
            f = stat().get(p.pid)
            if t and f and (not seen or seen[-1][1] != t): seen.append((round(1000 * (time.time() - start)), t, f[1]))
            time.sleep(0.002)
        p.kill(); p.wait()
        print(f"{name:10} " + "  ".join(f"{ms} ms: {t[0]}/{t[1]} (faults {f})" for ms, t, f in (seen if len(seen) < 12 else seen[:4] + seen[-7:])), flush=True)
after = stat()
rows = sorted(((b[1] - before.get(p, (0, 0, 0, 0))[1], b[3] - before.get(p, (0, 0, 0, 0))[3], p, b[0]) for p, b in after.items()), reverse=True)
print("faults and ticks since the start, by process:", *rows[:12], sep="\n  ")
