# Pinned exactly: the tofu binary by infra/versions.sh, the providers by
# .terraform.lock.hcl (hashes for linux_amd64 and darwin_arm64).
terraform {
  required_version = "= 1.13.11"

  required_providers {
    hcloud = {
      source  = "hetznercloud/hcloud"
      version = "= 1.71.0"
    }
    # Object Storage through its S3 API (Hetzner, the second provider, Garage).
    aws = {
      source  = "hashicorp/aws"
      version = "= 6.75.0"
    }
  }
}
