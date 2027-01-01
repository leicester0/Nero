# Backups

> **Held upstream reference.** The following describes historical upstream behavior, not verified Nero features or a runnable setup guide. Do not execute commands, authenticate, deploy, or change existing installations using this document. See [experimental status](../EXPERIMENT_STATUS.md).

The server binary writes the whole data folder (the access key and CLI logins included) to one archive sealed with a
password of at least 12 characters. It can run while the server runs.

```sh
NERO_PLATFORM_BACKUP_PASSWORD=… nero-platform-server backup --data-dir data --out ~/backups/openrustbot.orb
NERO_PLATFORM_BACKUP_PASSWORD=… nero-platform-server verify ~/backups/openrustbot.orb
NERO_PLATFORM_BACKUP_PASSWORD=… nero-platform-server restore ~/backups/openrustbot.orb --data-dir new-data
```

- **Where to keep it:** the archive must be written outside the data folder; keep it somewhere else too.
- **The secret key:** when it is given with `NERO_PLATFORM_SECRET_KEY` it is not in the archive. Keep it as well, or set
  the provider keys again after a restore.
- **Restoring:** `restore` needs a missing or empty data folder and refuses a backup from a newer server.
- **In Docker:** write the backup to `/tmp` in the container, copy it out with `docker cp`, and restore it into a new
  volume with a one-off container.
