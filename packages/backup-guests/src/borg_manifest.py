"""A hint to the single encrypted manifest chunk, never a second manifest."""
import hmac
import stat
import sys

from borg.archiver import Archive, Archiver, CommandError, Manifest, with_repository
from borg_progress import Progress

PREFIX = "backup-guests:manifest:1:"


def reference(key, name, items, chunk):
    # Borg authenticates the entire archive header. Also bind the hint to
    # the item stream because borg recreate can copy an old comment verbatim.
    data = PREFIX.encode() + name.encode() + b"\0" + chunk + b"".join(items)
    return PREFIX + chunk.hex() + ":" + key.id_hash(data).hex()


def lookup(archive):
    comment = archive.comment
    if not comment.startswith(PREFIX):
        return None
    try:
        chunk = bytes.fromhex(comment[len(PREFIX):].split(":", 1)[0])
    except ValueError:
        return None
    if len(chunk) == 32 and hmac.compare_digest(
            comment.encode(), reference(archive.key, archive.name_in_manifest,
                                        archive.metadata.items, chunk).encode()):
        return chunk
    return None


def install_writer():
    # The private prefix is removed before Borg parses or records argv.
    repo = meter = None
    if sys.argv[1:3] == ["create", "--expect-image"]:
        repo, image, expected = sys.argv[3:6]
        del sys.argv[2:6]
    native_create = Archiver.do_create.__wrapped__

    @with_repository(exclusive=True, compatibility=(Manifest.Operation.WRITE,))
    def guarded_create(self, args, repository, manifest, key):
        nonlocal meter
        if repo is not None:
            if (repository.id.hex() != repo or image not in manifest.archives
                    or manifest.archives[image].id.hex() != expected):
                raise CommandError("Root image changed before backup")
            # A previous attempt may have committed. Rust always verifies
            # the completed data archive independently before journal advance.
            if args.location.archive in manifest.archives:
                return
        phase = "upload image" if args.location.archive.startswith("incus-image--sha256-") else "upload data"
        with Progress(repository, phase, transfer=True) as meter:
            return native_create(self, args, repository, manifest, key)

    Archiver.do_create = guarded_create

    add_item, save = Archive.add_item, Archive.save

    def remember(self, item, *args, **kwargs):
        if meter is not None and meter.stats is None:
            meter.stats = kwargs.get("stats")
        if item.path == "manifest.json":
            if hasattr(self, "_manifest_chunk") or not stat.S_ISREG(item.mode) or item.get("source"):
                raise CommandError("Expected one regular manifest.json")
            self._manifest_chunk = item.chunks[0].id if len(item.chunks) == 1 else None
        return add_item(self, item, *args, **kwargs)

    def commit(self, name=None, comment=None, **kwargs):
        chunk = getattr(self, "_manifest_chunk", None)
        # Checkpoints carry explicit names. Leave those and custom comments alone.
        if name is None and not comment and chunk is not None:
            self.items_buffer.flush(flush=True)
            comment = reference(self.key, self.name, self.items_buffer.chunks, chunk)
        return save(self, name=name, comment=comment, **kwargs)

    Archive.add_item, Archive.save = remember, commit


if __name__ == "__main__":
    from borg.archiver import main
    install_writer()
    main()
