"""Private adapter for the pinned Borg 1 API; all deletion stays native to Borg.

The archive IDs approved by the Rust CLI must still match under Borg's exclusive
repository lock, including archives that may acquire shared image references.
"""
import json
import sys

from borg.archiver import Archiver, CommandError, Manifest, main, with_repository


@with_repository(exclusive=True, manifest=False)
def guarded_delete(self, args, repository):
    approved = json.load(sys.stdin)
    manifest, _ = Manifest.load(repository, (Manifest.Operation.DELETE,))
    inventory = {
        archive.name: archive.id.hex()
        for archive in manifest.archives.list(consider_checkpoints=True)
    }
    selected = list(approved["points"]) + approved["images"]
    if (
        repository.id.hex() != approved["repository_id"]
        or inventory != approved["archives"]
        or not selected
        or args.location.archive is not None
        or list(args.archives) != selected
        or any(name not in inventory for name in selected)
    ):
        raise CommandError("Borg repository changed after approval; removal refused")
    self.output_list = args.output_list
    self._delete_archives(args, repository)


Archiver.do_delete = guarded_delete
main()
