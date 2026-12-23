# The buckets of one environment, table of ADR-0008 п. 7 (4-09 S4). An S3 key
# of Hetzner reaches every bucket of its project, so each purpose has its own
# project and its own provider configuration: the key of `exports` (on the
# application nodes) never reaches the copies, and the node's key at the
# evidence provider cannot delete under the Compliance lock.
#
# The evidence bucket and pgBackRest repo2 belong at the second EU provider
# (O-13); until the owner decides, their endpoint is the fallback of ADR-0008
# п. 7: a separate Hetzner project in NBG1 with the same locks.

# Project `backup`, FSN1: pgBackRest repo1. Versions live <= 25 days in all
# (rotation <= 21, NoncurrentDays 1 rounded to midnight, Hetzner's own delay).
module "pg" {
  source               = "../s3_bucket"
  providers            = { aws = aws.backup }
  name                 = "${var.prefix}-pg"
  region               = var.regions["backup"]
  versioning           = true
  compliance_lock_days = 14
  lifecycle_rules = [
    { id = "noncurrent", prefix = "", noncurrent_days = 1 },
    { id = "delete-markers", prefix = "", expired_delete_marker = true },
  ]
}

# Project `backup`, FSN1: ClickHouse copies; the safety Expiration of 22 days
# bounds a copy whose rotation failed.
module "ch" {
  source               = "../s3_bucket"
  providers            = { aws = aws.backup }
  name                 = "${var.prefix}-ch"
  region               = var.regions["backup"]
  versioning           = true
  compliance_lock_days = 8
  lifecycle_rules = [
    { id = "safety-expiration", prefix = "", expiration_days = 22, noncurrent_days = 1 },
    { id = "delete-markers", prefix = "", expired_delete_marker = true },
  ]
}

# Project `exports`, FSN1: no versions and no lock, so crypto-shredding and the
# 7-day Expiration really remove a file (ADR-0007 п. 9, D-5 4-12, finding S-5).
module "exports" {
  source     = "../s3_bucket"
  providers  = { aws = aws.exports }
  name       = "${var.prefix}-exports"
  region     = var.regions["exports"]
  versioning = false
  lifecycle_rules = [
    { id = "expiration", prefix = "", expiration_days = 7 },
  ]
}

# Evidence: registry/, lifecycle/ forever, ledger/ 10 years (renewed lock),
# manifests/ and sops/ 400 days; every object under Compliance lock 400 days.
module "evidence" {
  source               = "../s3_bucket"
  providers            = { aws = aws.evidence }
  name                 = "${var.prefix}-evidence"
  region               = var.regions["evidence"]
  versioning           = true
  compliance_lock_days = 400
  lifecycle_rules = [
    { id = "manifests", prefix = "manifests/", expiration_days = 400 },
    { id = "sops", prefix = "sops/", expiration_days = 400 },
  ]
}

# pgBackRest repo2: WAL and the weekly full, lock 14 days, retention <= 21 days.
module "repo2" {
  source               = "../s3_bucket"
  providers            = { aws = aws.repo2 }
  name                 = "${var.prefix}-repo2"
  region               = var.regions["repo2"]
  versioning           = true
  compliance_lock_days = 14
  lifecycle_rules = [
    { id = "noncurrent", prefix = "", noncurrent_days = 1 },
    { id = "delete-markers", prefix = "", expired_delete_marker = true },
  ]
}
