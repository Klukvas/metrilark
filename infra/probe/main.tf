# The 4-09 S1 probe, kept as a regression: can `tofu plan -refresh=false` plan
# the kinds of resources 4-09 describes with placeholder credentials and no
# provider API? infra/check.sh runs it behind a dead proxy. Nothing here is
# ever applied; names and addresses are documentation values.
resource "hcloud_firewall" "probe" {
  name = "probe-firewall"

  rule {
    direction  = "in"
    protocol   = "tcp"
    port       = "443"
    source_ips = ["0.0.0.0/0", "::/0"]
  }
}

resource "hcloud_server" "probe" {
  name         = "probe-node"
  server_type  = "cx43"
  image        = "debian-13"
  location     = "hel1"
  backups      = false
  firewall_ids = [hcloud_firewall.probe.id]
}

resource "aws_s3_bucket" "probe" {
  bucket              = "probe-bucket.invalid"
  object_lock_enabled = true
}

resource "aws_s3_bucket_versioning" "probe" {
  bucket = aws_s3_bucket.probe.id

  versioning_configuration {
    status = "Enabled"
  }
}

resource "aws_s3_bucket_object_lock_configuration" "probe" {
  bucket = aws_s3_bucket.probe.id

  rule {
    default_retention {
      mode = "COMPLIANCE"
      days = 14
    }
  }
}

resource "aws_s3_bucket_lifecycle_configuration" "probe" {
  bucket = aws_s3_bucket.probe.id

  rule {
    id     = "noncurrent"
    status = "Enabled"
    filter {}

    noncurrent_version_expiration {
      noncurrent_days = 1
    }
  }
}

# Negative control: a data source must read the API during plan. With
# reach_api = true the plan has to fail on the dead proxy; if it passed, the
# wrapper would not be keeping providers offline.
variable "reach_api" {
  type    = bool
  default = false
}

data "hcloud_locations" "reach" {
  count = var.reach_api ? 1 : 0
}
