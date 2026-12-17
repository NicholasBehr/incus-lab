"""A hint to the single encrypted manifest chunk, never a second manifest."""
import hmac
import stat

from borg.archiver import Archive, CommandError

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
    add_item, save = Archive.add_item, Archive.save

    def remember(self, item, *args, **kwargs):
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
