"""Read-only Borg 1 adapter. One authenticated manifest and lock per read phase."""
import io
import json
import stat
import sys
from collections import OrderedDict
from contextlib import redirect_stdout
from itertools import islice

from borg import __version__
from borg.archiver import Archive, Archiver, CommandError, Manifest, main, with_repository
from borg.helpers import remove_surrogates
from borg_manifest import lookup


class Incremental:
    """Reuse authenticated chunk sizes only while the previous point still exists."""
    def __init__(self, repository, key, manifest, baseline):
        previous = Archive(repository, key, manifest, baseline)
        self.reusable = {}
        for item in previous.iter_items():
            if item.path.startswith("volumes/"):
                for chunk in item.get("chunks", ()):
                    # Bound extra memory. Overflow chunks take the full read path.
                    if len(self.reusable) < 2_000_000:
                        self.reusable[chunk.id] = chunk.size
        # Ask for the live repository index under the same lock. A cached
        # client index cannot establish that the remote still has a chunk.
        marker = None
        while page := repository.list(limit=8192, marker=marker):
            for ident in page:
                if ident in self.reusable:
                    self.reusable[ident] = -abs(self.reusable[ident])
            if marker == page[-1]:
                raise CommandError("Borg repository index did not advance")
            marker = page[-1]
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


def inspect_archive(archive, filename, layout, verify, incremental=None):
    if filename not in ("manifest.json", "image.json", "restore"):
        raise CommandError("Invalid metadata request")
    wanted = ("manifest.json", "config/instance.json") if filename == "restore" else (filename,)
    metadata = {}

    def selected(item):
        return layout or verify or item.path in wanted

    for item in archive.iter_items(selected, preload=verify and incremental is None):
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
        elif incremental is not None and item.path.startswith("volumes/"):
            incremental.check(archive, item)
        elif verify:
            if incremental is not None:
                archive.repository.preload([chunk.id for chunk in item.get("chunks", ())])
            archive.extract_item(item, dry_run=True)
    if incremental is not None:
        incremental.flush(archive)
        print(f"Volume verification read {incremental.read:,} bytes, reused {incremental.reused:,} bytes from prior verification", file=sys.stderr)
    if len(metadata) != len(wanted):
        raise CommandError("Missing archive metadata file")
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
            archive = Archive(batch if batch.data else repository, key, manifest, name)
            incremental = None
            if base and base[0] is not None:
                if not verify or not layout or filename != "manifest.json":
                    raise CommandError("Invalid incremental verification request")
                incremental = Incremental(repository, key, manifest, base[0])
            metadata = inspect_archive(archive, filename, layout, verify, incremental)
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
    native_check(self, args, repository)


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
Archiver.do_check = check
Archiver.do_prune = preview
Archiver.do_list = read
main()
