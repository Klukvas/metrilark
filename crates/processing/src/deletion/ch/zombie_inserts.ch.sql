SELECT query_id
FROM system.processes
WHERE user = {user:String}
  AND query_kind = {kind:String}
  AND toUnixTimestamp64Milli(now64(3)) - toInt64(elapsed * 1000) < {ack_ms:Int64}
