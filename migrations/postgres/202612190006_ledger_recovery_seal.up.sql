-- R-24. The worker reads the current unbroken certificate in the same
-- snapshot as the cursor. No table access to either cursor pointer.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;
CREATE FUNCTION public.ledger_recovery_seal()
RETURNS TABLE (certificate_id uuid, certificate_sha256 bytea, dataset_id uuid, activation_id uuid, epoch integer, txid bigint, seq bigint, sealed_until timestamptz, certificate_txid bigint, certificate_seq bigint, processed_until timestamptz, ordinary_until timestamptz, floor_p timestamptz, continuity_id uuid, snapshot_sha256 bytea)
LANGUAGE plpgsql STABLE SECURITY DEFINER
SET search_path = pg_catalog, public, pg_temp
AS $function$
BEGIN
  IF session_user <> ALL (ARRAY['ledger_writer']::name[]) THEN
    RAISE EXCEPTION USING ERRCODE='42501', MESSAGE='unauthorized function caller';
  END IF;
  RETURN QUERY
  SELECT s.certificate_id, s.input_sha256, c.dataset_id, c.activation_id, c.epoch,
         c.txid, c.seq, c.sealed_until, s.cursor_txid, s.cursor_seq,
         s.processed_until, s.ordinary_until, s.journal_exposure_floor_p,
         s.journal_exposure_continuity_id, sha256(convert_to(pg_current_snapshot()::text,'UTF8'))
    FROM public.ledger_cursor c
    JOIN public.ledger_ordinary_seal s ON s.certificate_id=c.ordinary_certificate_id
   WHERE s.proof_version=1 AND s.journal_exposure_state='known_clear'
     AND (s.dataset_id,s.activation_id,s.epoch)=(c.dataset_id,c.activation_id,c.epoch)
     AND (s.cursor_txid,s.cursor_seq)<=(c.txid,c.seq)
     AND s.ordinary_until<=s.journal_exposure_floor_p
     AND s.ordinary_until<=c.sealed_until+interval '1 hour'
     AND NOT EXISTS (
       SELECT 1 FROM public.ledger_ordinary_seal_violation v
        WHERE v.certificate_id=s.certificate_id
     );
END
$function$;
REVOKE ALL ON FUNCTION public.ledger_recovery_seal() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION public.ledger_recovery_seal() TO ledger_writer;
RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
