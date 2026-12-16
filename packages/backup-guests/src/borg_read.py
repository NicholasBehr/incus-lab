"""Read-only Borg 1 adapter. One authenticated manifest and lock per read phase."""
import io
import json
import stat
import sys
from contextlib import redirect_stdout

from borg import __version__
from borg.archiver import Archive, Archiver, CommandError, Manifest, main, with_repository
from borg.helpers import remove_surrogates


def inspect_archive(archive, filename, layout, verify):
    if filename not in ("manifest.json", "image.json"):
        raise CommandError("Invalid metadata request")
    metadata = None

    def selected(item):
        return layout or verify or item.path == filename

    for item in archive.iter_items(selected, preload=verify):
        if layout:
            # Stream the layout instead of buffering an entire filesystem in Python.
            print(json.dumps(dict(path=remove_surrogates(item.path),
                                  type=stat.filemode(item.mode)[0],
                                  source=remove_surrogates(item.get("source", "")))))
        if item.path == filename:
            if metadata is not None or not stat.S_ISREG(item.mode) or item.get("source"):
                raise CommandError("Invalid archive metadata file")
            # Use Borg's own extraction, including damaged-chunk and size checks.
            if not verify:
                archive.repository.preload([chunk.id for chunk in item.chunks])
            with io.TextIOWrapper(io.BytesIO()) as output, redirect_stdout(output):
                archive.extract_item(item, stdout=True)
                metadata = output.buffer.getvalue().decode("utf-8")
        elif verify:
            archive.extract_item(item, dry_run=True)
    if metadata is None:
        raise CommandError("Missing archive metadata file")
    return metadata


@with_repository(compatibility=(Manifest.Operation.READ,))
def read(self, args, repository, manifest, key):
    if not __version__.startswith("1."):
        raise CommandError("Borg 1.x required")
    archives = manifest.archives.list_considering(args)
    print(json.dumps(dict(repository=dict(id=repository.id.hex()),
                          encryption=dict(mode=key.ARG_NAME),
                          archives=[dict(name=a.name, id=a.id.hex()) for a in archives])),
          flush=True)
    for line in requests:
        name, filename, layout, verify = json.loads(line)
        try:
            archive = Archive(repository, key, manifest, name)
            metadata = inspect_archive(archive, filename, layout, verify)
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
