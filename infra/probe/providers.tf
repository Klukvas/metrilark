# Credentials come only from infra/tofu.sh, which passes placeholders in 4-09
# (no apply, O-1/O-9). No backend block: state stays local and outside git,
# SOPS-encrypted between runs (D-7, S15).
variable "hcloud_token" {
  description = "Hetzner Cloud API token of this environment's project (K-10)."
  type        = string
  sensitive   = true
}

variable "s3_access_key" {
  description = "Object Storage key of this environment's project (K-10)."
  type        = string
  sensitive   = true
}

variable "s3_secret_key" {
  description = "Object Storage secret of this environment's project (K-10)."
  type        = string
  sensitive   = true
}

variable "s3_endpoint" {
  description = "S3 endpoint of the Object Storage location (ADR-0008 п. 7: FSN1)."
  type        = string
  default     = "https://fsn1.your-objectstorage.com"
}

provider "hcloud" {
  token = var.hcloud_token
}

# Not AWS: every AWS-only lookup is off, so plan never needs an AWS account.
provider "aws" {
  region                      = "fsn1"
  access_key                  = var.s3_access_key
  secret_key                  = var.s3_secret_key
  skip_credentials_validation = true
  skip_requesting_account_id  = true
  skip_metadata_api_check     = true
  skip_region_validation      = true
  s3_use_path_style           = true

  endpoints {
    s3 = var.s3_endpoint
  }
}
