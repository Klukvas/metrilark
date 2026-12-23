# Values of production. Until 6-01 every address is a documentation value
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

# The main node is the dedicated AX42, ordered and run through Hetzner Robot,
# not Hetzner Cloud: OpenTofu does not create it (D-3). Its address enters as
# a value; its Robot firewall rules are data in robot-firewall.json.
variable "main_node_ipv4" {
  description = "Public IPv4 of the AX42 main node."
  type        = string
  default     = "203.0.113.10"
}

variable "main_node_ipv6" {
  description = "Public IPv6 network of the AX42 main node."
  type        = string
  default     = "2001:db8:a42::/64"
}

variable "dns_zone" {
  description = "DNS zone of production (O-2); a documentation name until the owner picks the domain."
  type        = string
  default     = "metrilark.invalid"
}

variable "status_page_target" {
  description = "CNAME target of the external status page (O-12); null until chosen."
  type        = string
  default     = null
}
