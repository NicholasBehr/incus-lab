DO $migration$
BEGIN
  IF to_regclass('public.oc_storages') IS NOT NULL THEN
    UPDATE public.oc_storages
       SET id = replace(id, 'local::/persist-data/nextcloud/', 'local::/data/nextcloud/')
     WHERE starts_with(id, 'local::/persist-data/nextcloud/');
  END IF;
END
$migration$;
