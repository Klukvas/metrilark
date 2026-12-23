# Credentials come only from infra/tofu.sh, which passes placeholders in 4-09
# (no apply, O-1/O-9). No backend block: state stays local and outside git,
# SOPS-encrypted between runs (D-7, S15).
variable "hcloud_token" {
  description = "Hetzner Cloud API token of this environment's project (K-10)."
  type        = string
  sensitive   = true
}

variable "s3_keys" {
  description = "Object Storage key per project: backup, exports, evidence, repo2 (K-10; one key never reaches another project)."
  type = map(object({
    access_key = string
    secret_key = string
  }))
  sensitive = true
}

variable "s3_endpoints" {
  description = "S3 endpoint per project. evidence and repo2: the second provider (O-13); until then the NBG1 fallback of ADR-0008 п. 7."
  type        = map(string)
  default = {
    backup   = "https://fsn1.your-objectstorage.com"
    exports  = "https://fsn1.your-objectstorage.com"
    evidence = "https://nbg1.your-objectstorage.com"
    repo2    = "https://nbg1.your-objectstorage.com"
  }
}

variable "s3_regions" {
  description = "S3 signing region per project, matching s3_endpoints."
  type        = map(string)
  default = {
    backup   = "fsn1"
    exports  = "fsn1"
    evidence = "nbg1"
    repo2    = "nbg1"
  }
}

variable "hcloud_dns_token" {
  description = "Hetzner API token of the project that holds only this environment's DNS zone (K-10: one zone)."
  type        = string
  sensitive   = true
}

provider "hcloud" {
  token = var.hcloud_token
}

# The DNS zone's own project, so its token reaches nothing else.
provider "hcloud" {
  alias = "dns"
  token = var.hcloud_dns_token
}

# Not AWS: every AWS-only lookup is off, so plan never needs an AWS account.
# One configuration per Object Storage project; there is no default one.
provider "aws" {
  alias                       = "backup"
  region                      = var.s3_regions["backup"]
  access_key                  = var.s3_keys["backup"].access_key
  secret_key                  = var.s3_keys["backup"].secret_key
  skip_credentials_validation = true
  skip_requesting_account_id  = true
  skip_metadata_api_check     = true
  skip_region_validation      = true
  s3_use_path_style           = true

  endpoints {
    s3 = var.s3_endpoints["backup"]
  }
}

provider "aws" {
  alias                       = "exports"
  region                      = var.s3_regions["exports"]
  access_key                  = var.s3_keys["exports"].access_key
  secret_key                  = var.s3_keys["exports"].secret_key
  skip_credentials_validation = true
  skip_requesting_account_id  = true
  skip_metadata_api_check     = true
  skip_region_validation      = true
  s3_use_path_style           = true

  endpoints {
    s3 = var.s3_endpoints["exports"]
  }
}

provider "aws" {
  alias                       = "evidence"
  region                      = var.s3_regions["evidence"]
  access_key                  = var.s3_keys["evidence"].access_key
  secret_key                  = var.s3_keys["evidence"].secret_key
  skip_credentials_validation = true
  skip_requesting_account_id  = true
  skip_metadata_api_check     = true
  skip_region_validation      = true
  s3_use_path_style           = true

  endpoints {
    s3 = var.s3_endpoints["evidence"]
  }
}

provider "aws" {
  alias                       = "repo2"
  region                      = var.s3_regions["repo2"]
  access_key                  = var.s3_keys["repo2"].access_key
  secret_key                  = var.s3_keys["repo2"].secret_key
  skip_credentials_validation = true
  skip_requesting_account_id  = true
  skip_metadata_api_check     = true
  skip_region_validation      = true
  s3_use_path_style           = true

  endpoints {
    s3 = var.s3_endpoints["repo2"]
  }
}
