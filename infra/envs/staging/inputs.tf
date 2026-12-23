# Values of staging. Until 6-01 every address is a documentation value
# (RFC 5737, RFC 3849) and the SSH key a placeholder; the operator replaces
# them with -var at apply time (owner actions W-5, W-9).
variable "operator_cidrs" {
  description = "Addresses SSH may come from (the operator's host)."
  type        = list(string)
  default     = ["192.0.2.10/32", "2001:db8:10::/48"]
}

variable "operator_ssh_public_key" {
  description = "The operator's SSH public key (public, not a secret)."
  type        = string
  default     = "ssh-ed25519 placeholder-replaced-at-6-01 operator"
}

variable "drill_vm_enabled" {
  description = "Create the drill VM (at most 24 h, ADR-0008 п. 15)."
  type        = bool
  default     = false
}

variable "drill_vm_delete_by" {
  description = "UTC deadline of the drill VM, YYYYMMDDtHHMMz."
  type        = string
  default     = "19700101t0000z"
}

variable "dns_zone" {
  description = "DNS zone of staging (O-2); a documentation name until the owner picks the domain."
  type        = string
  default     = "metrilark-staging.invalid"
}

variable "status_page_target" {
  description = "CNAME target of the external status page (O-12); null until chosen."
  type        = string
  default     = null
}
