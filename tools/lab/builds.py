"""Builds of tera, named by what they are made from.

A build is an installed tree with a code cache of its own, in the store
(`LAB_HOME`, default ~/.cache/tera-lab): DIR/bin/tera, DIR/share/tera,
DIR/cache. Its name is a hash of the sources (`Source.id`), so a commit, a
release and a working tree with the same sources are the same build, and
nobody waits for a turn or runs code that is out of date.

What is missing is downloaded (the archives of releases, and of main's CI
runs), copied (a tree that is installed elsewhere) or made: the Rust part by
cargo, the library from the build in the store that is most like it, of which
only the files that the change reaches are compiled again (`tera --image
update`, rvm/src/interp/image.rs).
"""
import contextlib, fcntl, functools, hashlib, json, os, platform, re, shutil, subprocess, sys, tempfile

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
STORE = os.environ.get("LAB_HOME") or os.path.expanduser("~/.cache/tera-lab")
REPOSITORY = "ruliana/teramim"
# What a build is made from. LIBRARY is what the image depends on.
LIBRARY = ["runtime", "export"]
SOURCES = ["rvm", "rust-toolchain.toml", *LIBRARY]
# What tools/install.sh installs, and of it the directory for modules of others.
SITE = "share/guile/site/3.0"
INSTALLED = ["bin/tera", "bin/tera-guild", "bin/tera-repl", "share/tera", "share/doc/tera", SITE, "lib/tera"]
# Builds kept in the store; the ones not used for longest go.
KEEP = 40
# CI's archive and the release's, by machine.
ARCHIVES = {
    ("Linux", "x86_64"): ("tera-x86_64-unknown-linux-gnu", "x86_64-unknown-linux-gnu"),
    ("Linux", "aarch64"): ("tera-ubuntu-24.04-arm", "aarch64-unknown-linux-gnu"),
    ("Darwin", "arm64"): ("tera-macos", "aarch64-apple-darwin"),
}


class LabError(Exception):
    """Said to the user as it is, without a backtrace."""


def say(text):
    print(f"lab: {text}", file=sys.stderr, flush=True)


def output(*command, cwd=ROOT, **options):
    p = subprocess.run(command, cwd=cwd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, **options)
    if p.returncode:
        raise LabError(f"{' '.join(command[:4])}: {p.stderr.decode(errors='replace').strip()[-1500:]}")
    return p.stdout


def git(*arguments, **options):
    return output("git", *arguments, **options).decode()


@contextlib.contextmanager
def locked(name):
    os.makedirs(STORE, exist_ok=True)
    with open(f"{STORE}/.{name}.lock", "w") as f:
        fcntl.flock(f, fcntl.LOCK_EX)
        yield


class Source:
    """The sources of a build: `files` maps each path to its git hash. A tree
    that is installed in DIR is its own source."""

    def __init__(self, label, files, commit=None, release=None, dir=None):
        self.label, self.files, self.commit, self.release, self.dir = label, files, commit, release, dir

    @property
    def id(self):
        lines = "".join(f"{p} {h}\n" for p, h in sorted(self.files.items()))
        return hashlib.sha256(lines.encode()).hexdigest()[:12]

    def library(self):
        return {p: h for p, h in self.files.items() if p.split("/")[0] in LIBRARY}


def commit_source(label, commit, release=None):
    listing = git("ls-tree", "-r", commit, *SOURCES).splitlines()
    files = {line.split("\t")[1]: line.split()[2] for line in listing}
    return Source(label, files, commit, release)


def hashed(names, dir=ROOT):
    """{name: git's hash} of the files NAMES in DIR. (Made here: a machine
    that only runs a build needs no git.)"""
    def blob(path):
        with open(path, "rb") as f:
            content = f.read()
        return hashlib.sha1(b"blob %d\0" % len(content) + content).hexdigest()

    return {n: blob(f"{dir}/{n}") for n in names}


def files_in(places, dir=ROOT):
    """The files that PLACES, files and directories in DIR, name or hold."""
    held = [os.path.relpath(f"{d}/{f}", dir) for p in places for d, _, files in os.walk(f"{dir}/{p}") for f in files]
    return [p for p in places if os.path.isfile(f"{dir}/{p}")] + held


def tree_source():
    """The working tree, with what is not committed."""
    names = git("ls-files", "-z", "--cached", "--others", "--exclude-standard", *SOURCES).split("\0")
    return Source(".", hashed([n for n in names if n and os.path.isfile(f"{ROOT}/{n}")]))


def installed_source(dir):
    """The tree that is installed in DIR. The files of the library have the
    names that they have in the sources, for `nearest`."""
    files = hashed(files_in(INSTALLED, dir), dir)
    return Source(dir, {n.removeprefix("share/tera/"): h for n, h in files.items()}, dir=dir)


def source(name):
    """The sources that NAME means: `.`, a directory with an installed tree,
    `release` (the last one), 1.1.3, `pr/212`, or whatever git takes for a
    commit."""
    if name == ".":
        return tree_source()
    if name == "release":
        name = json.loads(gh(f"repos/{REPOSITORY}/releases/latest"))["tag_name"]
    if os.path.isfile(f"{name}/bin/tera"):
        return installed_source(os.path.abspath(name))
    if re.fullmatch(r"v?\d+\.\d+\.\d+", name):
        tag = "v" + name.lstrip("v")
        fetch(f"refs/tags/{tag}:refs/tags/{tag}", f"refs/tags/{tag}")
        return commit_source(tag.lstrip("v"), git("rev-parse", f"{tag}^{{commit}}").strip(), tag)
    if m := re.fullmatch(r"pr/(\d+)", name):
        git("fetch", "-q", "origin", f"refs/pull/{m[1]}/head")
        return commit_source(name, git("rev-parse", "FETCH_HEAD").strip())
    try:
        commit = git("rev-parse", "--verify", "-q", f"{name}^{{commit}}").strip()
    except LabError:
        if not re.fullmatch(r"[0-9a-f]{40}", name):
            raise LabError(f"no build is called {name}: use `.`, `release`, 1.1.3, pr/N or a commit") from None
        fetch(name, name)
        commit = name
    return commit_source(commit[:7], commit)


def fetch(refspec, wanted):
    """Fetch, unless WANTED is here. (With a --depth git would also cut
    the history of HEAD to that depth.)"""
    if subprocess.run(["git", "rev-parse", "-q", "--verify", wanted + "^{commit}"], cwd=ROOT,
                      stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL).returncode:
        git("fetch", "-q", "origin", refspec)


class Build:
    """A build in the store."""

    def __init__(self, id, label):
        self.id, self.label, self.dir = id, label, f"{STORE}/builds/{id}"
        self.tera, self.cache = f"{self.dir}/bin/tera", f"{self.dir}/cache"

    def files(self):
        with open(f"{self.dir}/sources.json") as f:
            return json.load(f)

    def __str__(self):
        return self.id if self.label == self.id else f"{self.label} = {self.id}"


def build(name):
    """The build that NAME means, made if the store has none."""
    wanted = source(name)
    found = Build(wanted.id, wanted.label)

    def make_missing(how):
        with locked(wanted.id):
            if not os.path.exists(f"{found.dir}/sources.json") and make(wanted, found.dir, how):
                forget_old()

    make_missing(copy if wanted.dir else download)
    if not os.path.exists(f"{found.dir}/sources.json"):
        # Found without the lock: it can be this same build, under the name
        # of a commit with the same sources. Then nothing is missing now.
        base = nearest(wanted)
        make_missing(lambda wanted, work: compile_build(base, wanted, work))
    os.makedirs(found.cache, exist_ok=True)
    os.utime(found.dir)
    return found


def make(wanted, into, how):
    """Make INTO, if HOW(WANTED, DIR) can fill a directory."""
    os.makedirs(f"{STORE}/builds", exist_ok=True)
    work = tempfile.mkdtemp(prefix=".new-", dir=f"{STORE}/builds")
    try:
        if not how(wanted, work):
            return False
        shutil.rmtree(into, ignore_errors=True)
        os.rename(work, into)
    finally:
        shutil.rmtree(work, ignore_errors=True)
    # The compiler, into the cache of the build, where it is now.
    output(f"{into}/bin/tera", "-c", "#t", env=dict(os.environ, RVM_CACHE=f"{into}/cache"))
    # Last: a directory with this file is a whole build.
    with open(f"{into}/sources.json", "w") as f:
        json.dump(wanted.files, f)
    return True


def copy(tree, into):
    """The installed TREE, into another directory."""
    for part in INSTALLED:
        here, there = f"{tree.dir}/{part}", f"{into}/{part}"
        if os.path.isdir(here):
            shutil.copytree(here, there, symlinks=True)
        elif os.path.exists(here):
            os.makedirs(os.path.dirname(there), exist_ok=True)
            shutil.copy2(here, there)
    return True


# ------------------------------------------------------------- download

def gh(path):
    return output("gh", "api", path)


def machine():
    return ARCHIVES.get((platform.system(), platform.machine()), (None, None))


@functools.cache
def main_archives():
    """{commit: artifact} of the archives that CI keeps for main."""
    if not machine()[0]:
        return {}
    found = {}
    for page in range(1, 4):
        listing = json.loads(gh(f"repos/{REPOSITORY}/actions/artifacts?name={machine()[0]}&per_page=100&page={page}"))
        for a in listing["artifacts"]:
            run = a["workflow_run"]
            # (A pull request's archive is made from its merge with main; a
            # fork's main is not ours.)
            ours = run["head_branch"] == "main" and run["head_repository_id"] == run["repository_id"]
            if ours and not a["expired"]:
                found.setdefault(run["head_sha"], a["id"])
        if len(listing["artifacts"]) < 100:
            break
    return found


def download(wanted, work):
    """The archive for the commit of WANTED, unpacked in WORK, if there is one."""
    if not wanted.commit:
        return False
    with tempfile.TemporaryDirectory() as tmp:
        if wanted.release and machine()[1]:
            name = f"tera-{wanted.label}-{machine()[1]}.tar.gz"
            assets = json.loads(gh(f"repos/{REPOSITORY}/releases/tags/{wanted.release}"))["assets"]
            asset = next((a["id"] for a in assets if a["name"] == name), None)
            if not asset:
                return False
            say(f"downloading release {wanted.label}")
            archive = f"{tmp}/{name}"
            with open(archive, "wb") as f:
                f.write(output("gh", "api", "-H", "Accept: application/octet-stream",
                               f"repos/{REPOSITORY}/releases/assets/{asset}"))
        else:
            artifact = main_archives().get(wanted.commit)
            if not artifact:
                return False
            say(f"downloading CI's archive of {wanted.label}")
            with open(f"{tmp}/a.zip", "wb") as f:
                f.write(gh(f"repos/{REPOSITORY}/actions/artifacts/{artifact}/zip"))
            shutil.unpack_archive(f"{tmp}/a.zip", f"{tmp}/a")
            archive = f"{tmp}/a/{os.listdir(f'{tmp}/a')[0]}"
        output("tar", "-C", work, "--strip-components=1", "-xzf", archive)
        return True


# -------------------------------------------------------------- compile

def compile_build(base, wanted, work):
    with (contextlib.nullcontext(ROOT) if wanted.label == "." else checkout(wanted)) as tree:
        say(f"compiling {wanted.label} (Rust)")
        output("cargo", "build", "--release", "--manifest-path", f"{tree}/rvm/Cargo.toml")
        copy(base, work)
        target = os.environ.get("CARGO_TARGET_DIR", f"{tree}/rvm/target")
        shutil.copy2(f"{target}/release/tera", f"{work}/bin/tera")
        for part in LIBRARY:
            shutil.rmtree(f"{work}/share/tera/{part}")
            shutil.copytree(f"{tree}/{part}", f"{work}/share/tera/{part}")
        # (BASE may be a tree that somebody has installed modules into.)
        shutil.rmtree(f"{work}/{SITE}", ignore_errors=True)
        os.makedirs(f"{work}/{SITE}")
    if wanted.library() != library_of(base):
        say(f"compiling what differs from {base.id} in the library")
        update_library(base.dir, work)
    return True


def update_library(base, tree):
    """Give the installed TREE an image of its own library, from the one of
    the installed tree BASE. The tera of BASE exports the files that the one
    of TREE cannot start without (load.rs, `stage0`)."""
    with tempfile.TemporaryDirectory() as tmp:
        stage0 = f"{tmp}/stage0"
        with open(stage0, "w") as f:
            f.write(f'#!/bin/sh\nRVM_CACHE="{tmp}/cache" exec "{base}/bin/tera" "{base}/share/tera/export/export.scm" "$@"\n')
        os.chmod(stage0, 0o755)
        output(f"{tree}/bin/tera", "--image", "update", f"{base}/share/tera/tera.rvi", f"{tree}/share/tera/tera.rvi",
               env=dict(os.environ, RVM_STAGE0=stage0))


def library_of(base):
    return {p: h for p, h in base.files().items() if p.split("/")[0] in LIBRARY}


def nearest(wanted):
    """The build whose library has the fewest files that WANTED has not."""
    mine = set(wanted.library().items())
    stored = [Build(d, d) for d in os.listdir(f"{STORE}/builds")
              if os.path.exists(f"{STORE}/builds/{d}/sources.json")]
    if stored:
        return min(stored, key=lambda b: len(mine ^ set(library_of(b).items())))
    archives = main_archives()
    for commit in git("rev-list", "-100", wanted.commit or "HEAD").split():
        if commit in archives:
            return build(commit)
    if archives:
        newest = next(iter(archives))
        fetch(newest, newest)
        return build(newest)
    raise LabError("no build to start from: CI keeps none for this machine (docs/lab.md, Builds)")


@contextlib.contextmanager
def checkout(wanted):
    """The tree of a commit, in the one checkout that cargo knows."""
    tree = f"{STORE}/checkout"
    with locked("checkout"):
        if os.path.exists(tree):
            git("checkout", "-q", "--force", "--detach", wanted.commit, cwd=tree)
        else:
            git("worktree", "prune")
            git("worktree", "add", "-q", "--detach", tree, wanted.commit)
        yield tree


def forget_old():
    """Drop what was not used for longest."""
    base = f"{STORE}/builds"
    # (Not what another lab is making now, unless it died with it.)
    all_ = sorted((d for d in os.listdir(base) if not d.startswith(".")),
                  key=lambda d: os.path.getmtime(f"{base}/{d}"), reverse=True)
    for d in all_[KEEP:]:
        shutil.rmtree(f"{base}/{d}", ignore_errors=True)
