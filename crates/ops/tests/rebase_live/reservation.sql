-- Only for a fresh, isolated journal after bootstrap_dataset(). The test
-- supplies the post-reservation state; it does not exercise promotion.
BEGIN;
DO $$
BEGIN
  IF current_database() <> 'metrilark_readback_fixture'
     OR (SELECT count(*) FROM journal.journal_meta WHERE generation=1 AND phase='active') <> 1
     OR EXISTS (SELECT FROM journal.generation_lineage) THEN
    RAISE EXCEPTION 'expected disposable bootstrap database';
  END IF;
END $$;
UPDATE journal.journal_meta SET dataset_id='00000000-0000-0000-0000-000000000051', generation=2, epoch=2,
 activation_id='00000000-0000-0000-0000-000000000053', phase='pending',
 operation_id='00000000-0000-0000-0000-000000000037', maint_paused_at=now(), maint_pause_reason='step8 fixture';
INSERT INTO journal.generation_lineage
 (dataset_id,parent_activation_id,child_activation_id,assignment_id,operation_id,target_slot,target_incarnation,
  coverage_kind,certificate_kind,closed_h,parent_generation,child_generation,system_identifier,parent_timeline,
  child_timeline,fork_lsn,surviving_bottom,surviving_txid,surviving_seq,receipt_id,coverage_id,coverage_bytes,
  coverage_rows,receipt_sha256,coverage_sha256)
SELECT dataset_id,'00000000-0000-0000-0000-000000000052',activation_id,gen_random_uuid(),operation_id,active_slot,
 incarnation,'monotone_highwater_suffix','monotone_processed','91'::xid8,1,2,1,1,2,'0/3060',false,'90'::xid8,90,
 '00000000-0000-0000-0000-0000000000a1','00000000-0000-0000-0000-0000000000c1',360,1,
 decode(repeat('ab',32),'hex'),decode('c3d0ec541a8cbe24677e0471c3dd50c695fe4f6d7966c82b8764c9babb1405e9','hex') FROM journal.journal_meta;
INSERT INTO journal.ledger_position (dataset_id,activation_id,epoch,txid,seq,at)
VALUES ('00000000-0000-0000-0000-000000000051','00000000-0000-0000-0000-000000000052',1,'150'::xid8,150,now())
ON CONFLICT(singleton) DO UPDATE SET dataset_id=EXCLUDED.dataset_id, activation_id=EXCLUDED.activation_id,
 epoch=1,txid=EXCLUDED.txid,seq=150,at=now();
COMMIT;
