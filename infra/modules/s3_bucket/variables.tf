variable "name" {
  description = "Bucket name; the policy recognises the purpose by its suffix (-pg, -ch, -exports, -evidence, -repo2)."
  type        = string
}

variable "region" {
  description = "S3 signing region of the location (Hetzner: fsn1, nbg1); set on every resource, aws 6 would otherwise sign for us-east-1."
  type        = string
}

variable "versioning" {
  description = "Versioning on (required by Object Lock)."
  type        = bool
}

variable "compliance_lock_days" {
  description = "Default Object Lock retention in COMPLIANCE mode, or null for a bucket without lock."
  type        = number
  default     = null

  validation {
    condition     = var.compliance_lock_days == null || var.versioning
    error_message = "Object Lock needs versioning."
  }
}

variable "lifecycle_rules" {
  description = "Lifecycle rules: id, prefix (\"\" for the whole bucket), and any of expiration_days, noncurrent_days, expired_delete_marker."
  type = list(object({
    id                    = string
    prefix                = string
    expiration_days       = optional(number)
    noncurrent_days       = optional(number)
    expired_delete_marker = optional(bool, false)
  }))

  validation {
    condition     = alltrue([for rule in var.lifecycle_rules : !(rule.expiration_days != null && rule.expired_delete_marker)])
    error_message = "A lifecycle rule has one expiration: days or expired_delete_marker, not both."
  }
}
