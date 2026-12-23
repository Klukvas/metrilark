variable "name" {
  description = "Server name, also the prefix of its primary IPs."
  type        = string
}

variable "server_type" {
  description = "Hetzner Cloud server type (ADR-0009: CX43 second node, CCX33 drill VM)."
  type        = string
}

variable "location" {
  description = "Hetzner location of the server and its primary IPs."
  type        = string
}

variable "image" {
  description = "A named OS image. Never a snapshot: a node is rebuilt, not restored from an image (AUTH-COHERENT-WHOLE-NODE-ROLLBACK)."
  type        = string

  validation {
    condition     = can(regex("^[a-z][a-z0-9.-]+$", var.image))
    error_message = "image must be a named OS image such as debian-13, not a snapshot id."
  }
}

variable "firewall_selector" {
  description = "Value of the metrilark-fw label; the firewall of that role applies to the server by label."
  type        = string
}

variable "labels" {
  description = "Extra labels (environment, role)."
  type        = map(string)
  default     = {}
}

variable "ssh_key_ids" {
  description = "Operator SSH keys; without one Hetzner would mail a root password."
  type        = list(string)
}

variable "user_data" {
  description = "cloud-init document; holds no secrets (secrets arrive with release.sh)."
  type        = string
}

variable "protected" {
  description = "Delete and rebuild protection (production)."
  type        = bool
}
