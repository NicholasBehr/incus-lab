"""Borg 1.4.5 entry point for an independently reviewed, exclusive compact."""
import json
import sys

from borg import __version__
from borg.archiver import Archiver, CommandError, Manifest, main, with_repository

native = Archiver.do_compact.__wrapped__


@with_repository(exclusive=True, compatibility=(Manifest.Operation.DELETE,))
def compact(self, args, repository, manifest, key):
    plan = json.load(sys.stdin)
    live = {a.name: a.id.hex() for a in manifest.archives.list(consider_checkpoints=True)}
    if (__version__ != "1.4.5" or not key.ARG_NAME.startswith("repokey")
            or not live or plan != {"repository": repository.id.hex(), "archives": live}
            or args.cleanup_commits or args.dry_run):
        raise CommandError("Repository or compact plan changed")
    native(self, args, repository)


Archiver.do_compact = compact
main()
