"""Export Borg's native encrypted key and its repository identity together."""
import json

from borg import __version__
from borg.archiver import Archiver, CommandError, KeyManager, Manifest, main, with_repository


@with_repository(compatibility=(Manifest.Operation.READ,))
def recovery(self, args, repository, manifest, key):
    if (not __version__.startswith("1.") or key.ARG_NAME not in ("repokey", "repokey-blake2")
            or args.location.archive is not None or args.path != "-"):
        raise CommandError("Expected an encrypted Borg 1 repokey repository")
    manager = KeyManager(repository)
    manager.load_keyblob()
    print(json.dumps(dict(repository=dict(id=repository.id.hex()),
                          encryption=dict(mode=key.ARG_NAME),
                          version="borg " + __version__,
                          export=manager.get_keyfile_data())))


Archiver.do_key_export = recovery
main()
