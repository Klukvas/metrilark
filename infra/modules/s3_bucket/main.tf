# One Object Storage bucket with its versioning, Object Lock and lifecycle
# (4-09 S4, ADR-0008 п. 7). The child resources name the bucket by its literal
# name rather than by the bucket's id, so the plan already shows which bucket
# each setting belongs to and infra-policy can check them per bucket.
resource "aws_s3_bucket" "bucket" {
  bucket              = var.name
  region              = var.region
  object_lock_enabled = var.compliance_lock_days != null
}

resource "aws_s3_bucket_versioning" "bucket" {
  count  = var.versioning ? 1 : 0
  bucket = var.name
  region = var.region

  versioning_configuration {
    status = "Enabled"
  }

  depends_on = [aws_s3_bucket.bucket]
}

resource "aws_s3_bucket_object_lock_configuration" "bucket" {
  count  = var.compliance_lock_days == null ? 0 : 1
  bucket = var.name
  region = var.region

  rule {
    default_retention {
      mode = "COMPLIANCE"
      days = var.compliance_lock_days
    }
  }

  depends_on = [aws_s3_bucket_versioning.bucket]
}

resource "aws_s3_bucket_lifecycle_configuration" "bucket" {
  bucket = var.name
  region = var.region

  dynamic "rule" {
    for_each = var.lifecycle_rules
    content {
      id     = rule.value.id
      status = "Enabled"

      filter {
        prefix = rule.value.prefix
      }

      dynamic "expiration" {
        for_each = rule.value.expiration_days != null ? [rule.value.expiration_days] : []
        content {
          days = expiration.value
        }
      }

      dynamic "expiration" {
        for_each = rule.value.expired_delete_marker ? [true] : []
        content {
          expired_object_delete_marker = true
        }
      }

      dynamic "noncurrent_version_expiration" {
        for_each = rule.value.noncurrent_days != null ? [rule.value.noncurrent_days] : []
        content {
          noncurrent_days = noncurrent_version_expiration.value
        }
      }
    }
  }

  depends_on = [aws_s3_bucket_versioning.bucket]
}
