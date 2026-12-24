"""Read-only Borg 1 adapter. One authenticated manifest and lock per read phase."""
import hashlib
import io
import os
import json
import stat
import sys
import time
from collections import OrderedDict
from contextlib import nullcontext, redirect_stdout
from itertools import islice

from borg import __version__, archive as archive_module
from borg.archive import MetadataCollector
from borg.archiver import Archive, Archiver, CommandError, Manifest, main, with_repository
from borg.helpers import remove_surrogates
from borg.remote import ConnectionClosed
from borg_manifest import lookup
from borg_progress import PREFIX, Progress


class Source:
    """Compare an authenticated archive to a private immutable capture, without extraction."""
    def __init__(self, root, key, reuse):
        self.root = root
        self.key = key
        self.prior = {} if reuse else None
        self.expected = {"volumes/" + name for name in os.listdir(os.path.join(root, "volumes"))}
        if self.expected not in ({"volumes/persist"}, {"volumes/persist", "volumes/persist-data"}):
            raise CommandError("Unexpected capture layout")
        self.links = {}
        self.read = self.reused = self.hash_ns = 0
        self.collector = MetadataCollector(noatime=True, noctime=False, nobirthtime=True,
                                           numeric_ids=True, noflags=False, noacls=False, noxattrs=False)

    @staticmethod
    def signature(item):
        # Keep one fixed-size fingerprint even for multi-gigabyte files.
        chunks = hashlib.sha256()
        for chunk in item.chunks:
            chunks.update(chunk.id)
            chunks.update(chunk.size.to_bytes(8, "big"))
        return item.get("ctime"), item.mtime, item.get("size"), chunks.digest()

    def remember(self, item):
        if (self.prior is not None and len(self.prior) < 200000 and
                "chunks" in item and "ctime" in item and "chunks_healthy" not in item):
            self.prior[item.path] = self.signature(item)

    def check(self, item):
        # Only descend through directories already matched by lstat. Never
        # resolve archive-supplied links or open a special file for reading.
        name = item.path
        if name not in self.expected or "chunks_healthy" in item:
            raise CommandError("Unexpected, duplicate or damaged volume item")
        self.expected.remove(name)
        path = os.path.join(self.root, name)
        st = os.lstat(path)
        attrs = self.collector.stat_attrs(st, path)
        for k in ("mode", "uid", "gid", "mtime", "ctime", "xattrs", "acl_access",
                  "acl_default", "acl_extended", "acl_nfs4", "bsdflags"):
            if item.get(k) != attrs.get(k):
                raise CommandError(f"Snapshot {k} differs for {name!r}")
        if stat.S_ISDIR(st.st_mode):
            with os.scandir(path) as entries:
                for entry in entries:
                    if not stat.S_ISSOCK(entry.stat(follow_symlinks=False).st_mode):
                        self.expected.add(name + "/" + entry.name)
            return
        if stat.S_ISLNK(st.st_mode):
            if os.readlink(path) != item.source:
                raise CommandError("Snapshot symlink differs")
            return
        if st.st_nlink > 1:
            first = self.links.setdefault((st.st_dev, st.st_ino), name)
            if first != name:
                if item.get("source") != first:
                    raise CommandError("Snapshot hardlink differs")
                return
        if item.get("source"):
            raise CommandError("Unexpected archive hardlink")
        if not stat.S_ISREG(st.st_mode):
            if stat.S_ISCHR(st.st_mode) or stat.S_ISBLK(st.st_mode):
                if item.rdev != st.st_rdev:
                    raise CommandError("Snapshot device differs")
            return
        if "chunks" not in item or sum(c.size for c in item.chunks) != st.st_size:
            raise CommandError("Snapshot file size differs")
        if self.prior and name in self.prior and self.prior[name] == self.signature(item):
            self.reused += st.st_size
            return
        with open(path, "rb") as stream:
            for chunk in item.chunks:
                if not 0 < chunk.size <= 16 * 1024 * 1024:
                    raise CommandError("Invalid Borg chunk length")
                started = time.monotonic_ns()
                data = stream.read(chunk.size)
                if len(data) != chunk.size or self.key.id_hash(data) != chunk.id:
                    raise CommandError(f"Snapshot contents differ for {name!r}")
                self.read += len(data)
                self.hash_ns += time.monotonic_ns() - started
            if stream.read(1):
                raise CommandError("Snapshot file has trailing data")

    def finish(self):
        if self.expected:
            raise CommandError(f"Snapshot has {len(self.expected)} missing archive entries")
        print(f"{PREFIX}Snapshot comparison hashed {self.read:,} bytes, reused {self.reused:,} bytes", file=sys.stderr)


class Incremental:
    """Reuse authenticated chunk sizes only while the previous point still exists."""
    def __init__(self, repository, key, manifest, baseline, source):
        # A cached immutable image still needs every chunk in the live
        # index. Use the volume index scan instead of downloading it twice.
        image_chunks = set()
        if isinstance(baseline, list):
            baseline, image = baseline
            if image is not None:
                for item in Archive(repository, key, manifest, image).iter_items():
                    if "chunks_healthy" in item:
                        raise CommandError("Root image contains damaged chunks")
                    image_chunks.update(chunk.id for chunk in item.get("chunks", ()))
        previous = Archive(repository, key, manifest, baseline)
        self.reusable = {}
        for item in previous.iter_items():
            if item.path.startswith("volumes/"):
                if source:
                    source.remember(item)
                for chunk in item.get("chunks", ()):
                    # Bound extra memory. Overflow chunks take the full read path.
                    if len(self.reusable) < 2_000_000:
                        self.reusable[chunk.id] = chunk.size
        # Ask for the live repository index under the same lock. A cached
        # client index cannot establish that the remote still has a chunk.
        marker = None
        while page := repository.list(limit=8192, marker=marker):
            image_chunks.difference_update(page)
            for ident in page:
                if ident in self.reusable:
                    self.reusable[ident] = -abs(self.reusable[ident])
            if marker == page[-1]:
                raise CommandError("Borg repository index did not advance")
            marker = page[-1]
        if image_chunks:
            raise CommandError("Verified root image payload missing from repository index")
        self.read = self.reused = 0
        self.required = []

    def check(self, archive, item):
        if "chunks_healthy" in item:
            raise CommandError("File contains damaged chunks")
        if "chunks" not in item:
            return
        size = 0
        for chunk in item.chunks:
            size += chunk.size
            if chunk.size > 0 and self.reusable.get(chunk.id) == -chunk.size:
                self.reused += chunk.size
            else:
                self.required.append(chunk)
                if len(self.required) == 64:
                    self.flush(archive)
        if "size" in item and item.size != size:
            raise CommandError("File size and chunk sizes differ")

    def flush(self, archive):
        required, self.required = self.required, []
        if required:
            stream = archive.pipeline.fetch_many([chunk.id for chunk in required])
            for chunk, data in zip(required, stream, strict=True):
                if len(data) != chunk.size:
                    raise CommandError("Chunk size mismatch")
                self.read += len(data)


class ImageHash(io.RawIOBase):
    """Hash Borg's authenticated extraction without staging a second image."""
    def __init__(self):
        super().__init__()
        self.hash = hashlib.sha256()
        self.files = []

    def writable(self):
        return True

    def write(self, data):
        self.hash.update(data)
        return len(data)


def inspect_archive(archive, filename, layout, verify, incremental=None, source=None):
    if filename not in ("manifest.json", "image.json", "restore"):
        raise CommandError("Invalid metadata request")
    wanted = ("manifest.json", "config/instance.json") if filename == "restore" else (filename,)
    metadata = {}
    image = ImageHash() if verify and filename == "image.json" else None

    def selected(item):
        return layout or verify or item.path in wanted

    for item in archive.iter_items(selected, preload=verify and incremental is None):
        if source and item.path.startswith("volumes/"):
            source.check(item)
        if layout:
            # Stream the layout instead of buffering an entire filesystem in Python.
            print(json.dumps(dict(path=remove_surrogates(item.path),
                                  type=stat.filemode(item.mode)[0],
                                  source=remove_surrogates(item.get("source", "")))))
        if item.path in wanted:
            if item.path in metadata or not stat.S_ISREG(item.mode) or item.get("source"):
                raise CommandError("Invalid archive metadata file")
            if item.path == "manifest.json":
                hint = lookup(archive)
                if hint is not None and [chunk.id for chunk in item.chunks] != [hint]:
                    raise CommandError("Manifest reference disagrees with archived file")
            # Use Borg's own extraction, including damaged-chunk and size checks.
            if not verify or incremental is not None:
                archive.repository.preload([chunk.id for chunk in item.chunks])
            with io.TextIOWrapper(io.BytesIO()) as output, redirect_stdout(output):
                archive.extract_item(item, stdout=True)
                metadata[item.path] = output.buffer.getvalue().decode("utf-8")
        elif image is not None:
            image.files.append(item.path)
            output = io.TextIOWrapper(image)
            with redirect_stdout(output):
                archive.extract_item(item, stdout=True)
            output.detach()
        elif incremental is not None and item.path.startswith("volumes/"):
            incremental.check(archive, item)
        elif verify:
            if incremental is not None:
                archive.repository.preload([chunk.id for chunk in item.get("chunks", ())])
            archive.extract_item(item, dry_run=True)
    if incremental is not None:
        incremental.flush(archive)
        print(f"{PREFIX}Volume verification read {incremental.read:,} bytes, reused {incremental.reused:,} bytes from prior verification", file=sys.stderr)
    if source:
        source.finish()
    if len(metadata) != len(wanted):
        raise CommandError("Missing archive metadata file")
    if image is not None:
        record = json.loads(metadata[filename])
        if image.files != record["files"] or image.hash.hexdigest() != record["fingerprint"]:
            # Emit a fixed protocol error before terminating. Never interpolate
            # provider-controlled metadata into terminal diagnostics.
            print(json.dumps({"invalid_image": True}), flush=True)
            raise CommandError("Root image payload differs from the recorded Incus fingerprint")
    return json.dumps([metadata[path] for path in wanted]) if filename == "restore" else metadata[filename]


class Batch:
    """Prefetch ciphertext only. Borg still authenticates and decodes each item."""

    def __init__(self, repository):
        self.repository = repository
        self.data = OrderedDict()
        self.available = 16 * 1024 * 1024

    def fetch(self, ids):
        # Cache only encrypted metadata under this one manifest lock. Large
        # entries and evictions fall through to normal repository reads.
        keys = [k for k in dict.fromkeys(islice(ids, 128)) if k not in self.data]
        for key, value in zip(keys, self.repository.get_many(keys), strict=True):
            while self.data and self.available < len(value):
                self.available += len(self.data.popitem(last=False)[1])
            if len(value) <= self.available:
                self.data[key] = value
                self.available -= len(value)

    def get(self, key):
        return self.data[key] if key in self.data else self.repository.get(key)

    def preload(self, ids):
        self.repository.preload([k for k in ids if k not in self.data])

    def get_many(self, ids, is_preloaded=False):
        missing = [k for k in ids if k not in self.data]
        stream = self.repository.get_many(missing, is_preloaded=is_preloaded)
        if len(missing) == len(ids):
            yield from stream
            return
        for k in ids:
            yield self.data[k] if k in self.data else next(stream)


def prefetch_images(batch, key, manifest, names):
    # Only warm the bounded ciphertext cache. The normal inspection still
    # validates the complete layout and extracts image.json through Borg.
    if not 1 <= len(names) <= 128:
        raise CommandError("Invalid image batch")
    batch.fetch(manifest.archives[name].id for name in names)
    archives = [Archive(batch, key, manifest, name) for name in names]
    batch.fetch(chunk for archive in archives for chunk in archive.metadata.items)
    batch.fetch(chunk.id for archive in archives
                for item in archive.iter_items(lambda item: item.path == "image.json")
                for chunk in item.chunks)
    print("true", flush=True)


def manifests(batch, key, manifest, names, shallow):
    if not 1 <= len(names) <= 128:
        raise CommandError("Invalid manifest batch")
    batch.fetch(manifest.archives[name].id for name in names)
    selected = []
    for name in names:
        archive = Archive(batch, key, manifest, name)
        hint = lookup(archive) if shallow else None
        selected.append((None if hint else archive, hint))

    batch.fetch(chunk for archive, _ in selected if archive for chunk in archive.metadata.items)
    records = []
    chunks = []
    for archive, hint in selected:
        if hint is not None:
            chunks.append(hint)
            records.append((None, None, hint))
            continue
        items = archive.iter_items(lambda item: item.path == "manifest.json")
        item = next(items, None)
        if (item is None or next(items, None) is not None
                or not stat.S_ISREG(item.mode) or item.get("source")):
            raise CommandError(f"Invalid manifest in {archive.name_in_manifest}")
        chunks.extend(chunk.id for chunk in item.chunks)
        records.append((archive, item, None))
    batch.fetch(chunks)
    for archive, item, hint in records:
        if hint is not None:
            data = key.decrypt(hint, batch.get(hint))
            print(json.dumps(bytes(data).decode("utf-8")), flush=True)
            continue
        batch.preload([chunk.id for chunk in item.chunks])
        with io.TextIOWrapper(io.BytesIO()) as output, redirect_stdout(output):
            archive.extract_item(item, stdout=True)
            metadata = output.buffer.getvalue().decode("utf-8")
        print(json.dumps(metadata), flush=True)


@with_repository(compatibility=(Manifest.Operation.READ,))
def read(self, args, repository, manifest, key):
    if not __version__.startswith("1."):
        raise CommandError("Borg 1.x required")
    archives = manifest.archives.list_considering(args)
    header = dict(repository=dict(id=repository.id.hex()),
                  encryption=dict(mode=key.ARG_NAME), archives=[])
    global header_started
    header_started = True
    print(json.dumps([header, len(archives)]))
    for start in range(0, len(archives), 256):
        print(json.dumps([dict(name=a.name, id=a.id.hex()) for a in archives[start:start + 256]]))
    sys.stdout.flush()
    batch = Batch(repository)
    for line in requests:
        request = json.loads(line)
        if isinstance(request, dict):
            try:
                if "images" in request:
                    prefetch_images(batch, key, manifest, request["images"])
                else:
                    manifests(batch, key, manifest, request["manifests"], request.get("shallow", False))
            except Exception as error:
                raise CommandError(f"Cannot read metadata batch: {error}") from error
            continue
        name, filename, layout, verify, *base = request
        try:
            source = Source(base[1], key, base[2]) if len(base) == 3 and base[1] else None
            progress = nullcontext()
            if verify or source:
                phase = "verify image" if filename == "image.json" else "verify data"
                progress = Progress(repository, phase if verify else "compare",
                                    label="Verifying archive" if verify else "Comparing snapshot",
                                    source=source, quiet=True)
            with progress as meter:
                archive = Archive(batch if batch.data else repository, key, manifest, name)
                incremental = None
                if base and base[0] is not None:
                    if not verify or not layout or filename != "manifest.json":
                        raise CommandError("Invalid incremental verification request")
                    incremental = Incremental(repository, key, manifest, base[0], source)
                    meter.incremental = incremental
                metadata = inspect_archive(archive, filename, layout, verify, incremental, source)
        except Exception as error:
            # A failed read may leave prefetched chunks outstanding. Abort the
            # session and identify the archive without printing the SSH URL.
            raise CommandError(f"Cannot read {name!r}: {error}") from error
        # A JSON string terminates the stream of item objects for this request.
        print(json.dumps(metadata), flush=True)


# Run the normal non-repairing check under its native exclusive lock. Loading
# the manifest here lets us enforce the preflight on the very same repository.
native_check = Archiver.do_check.__wrapped__


@with_repository(exclusive=True, compatibility=(Manifest.Operation.READ,))
def check(self, args, repository, manifest, key):
    if (not __version__.startswith("1.") or not args.verify_data or args.repair
            or not key.ARG_NAME.startswith(("repokey", "keyfile"))
            or len(repository.id) != 32
            or any(len(entry.id) != 32 for entry in manifest.archives.list())):
        raise CommandError("Expected an encrypted Borg 1 repository and full verification")
    # Observe native counters. Keep all verification, error handling and
    # repository locking in the pinned Borg implementation.
    original = archive_module.ProgressIndicatorPercent

    class Indicator(original):
        def show(self, current=None, **kwargs):
            if self.msgid in ("check.verify_data", "check.rebuild_refcounts"):
                count = self.counter if current is None else current
                unit = "chunks" if self.msgid == "check.verify_data" else "archives"
                progress.set_work(count, self.total, unit)
                progress.label = f"Checking {unit}  {count:,}/{self.total:,}"
                if self.total:
                    progress.label += f"  {100 * count / self.total:.1f}%"
            return super().show(current, **kwargs)

        def finish(self):
            if self.msgid == "check.verify_data":
                progress.set_work(self.counter, self.total, "chunks")
                progress.label = f"Data scan ended  {self.counter:,}/{self.total:,} chunks"
                progress.report()
            elif self.msgid == "check.rebuild_refcounts":
                progress.set_work(self.counter, self.total, "archives")
                progress.label = f"Archive scan ended  {self.counter:,}/{self.total:,} archives"
            return super().finish()

    with Progress(repository, "check", label="Checking repository and index", counters=True) as progress:
        archive_module.ProgressIndicatorPercent = Indicator
        try:
            native_check(self, args, repository)
        finally:
            archive_module.ProgressIndicatorPercent = original


# Keep native retention rules and cache handling. Mutation uses a separate
# adapter that checks the approved inventory under the exclusive lock.
native_prune = Archiver.do_prune.__wrapped__


@with_repository(exclusive=True, compatibility=(Manifest.Operation.DELETE,))
def preview(self, args, repository, manifest, key):
    if not args.dry_run or not args.glob_archives:
        raise CommandError("Only retention previews are supported")
    for pattern in args.glob_archives.split(","):
        args.glob_archives = pattern
        native_prune(self, args, repository, manifest, key)


# Borg prompts must not consume the request stream or block awaiting a request
# while the parent waits for the inventory. Credentials come from Borg's env.
requests, sys.stdin = sys.stdin, io.StringIO()
if sys.argv[1:2] == ["extract"]:
    expected_repo = None
    if sys.argv[2:3] == ["--expect-restore"]:
        expected_repo, expected_archive = sys.argv[3:5]
        del sys.argv[2:5]
    native_extract = Archiver.do_extract.__wrapped__

    @with_repository(compatibility=(Manifest.Operation.READ,))
    def extract(self, args, repository, manifest, key):
        if expected_repo is not None and (repository.id.hex() != expected_repo or
                manifest.archives[args.location.archive].id.hex() != expected_archive):
            raise CommandError("Repository or archive changed after restore approval")
        phase = "restore image" if args.location.archive.startswith("incus-image--sha256-") else "restore data"
        with Progress(repository, phase, transfer=True):
            return native_extract(self, args, repository=repository, manifest=manifest, key=key)

    Archiver.do_extract = extract

Archiver.do_check = check
Archiver.do_prune = preview
# Only a transport failure before the first list response is eligible for
# retry. Never classify an SSH negotiation failure (e.g. wrong key), a Borg
# lock timeout, or an error in an already-established session as transient.
header_started = False


def read_session(self, args):
    try:
        return read(self, args)
    except (ConnectionClosed, ConnectionResetError, TimeoutError) as error:
        if header_started or type(error) not in (ConnectionClosed, ConnectionResetError, TimeoutError):
            raise
        print("Borg connection interrupted before repository inventory", file=sys.stderr)
        raise SystemExit(75) from None


Archiver.do_list = read_session
main()
