variable "zone" {
  description = "The environment's DNS zone (O-2); a documentation name until the owner picks the domain."
  type        = string
}

variable "protected" {
  description = "Delete and change protection (production)."
  type        = bool
}

variable "main_ipv4" {
  type = string
}

variable "main_ipv6" {
  type = string
}

variable "secondary_ipv4" {
  type = string
}

variable "secondary_ipv6" {
  type = string
}

variable "status_page_target" {
  description = "CNAME target of the status page hosted outside Hetzner (O-12, 4-08 S17); null until chosen."
  type        = string
  default     = null
}
