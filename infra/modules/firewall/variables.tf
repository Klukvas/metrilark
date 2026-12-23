variable "name" {
  type = string
}

variable "selector" {
  description = "Value of the metrilark-fw label of the servers this firewall applies to."
  type        = string
}

variable "public_web" {
  description = "Open 80 and 443 to everyone (Caddy); off for the drill VM."
  type        = bool
}

variable "operator_cidrs" {
  description = "Where SSH may come from: the operator's addresses only."
  type        = list(string)

  validation {
    condition     = length(var.operator_cidrs) > 0 && alltrue([for cidr in var.operator_cidrs : !contains(["0.0.0.0/0", "::/0"], cidr)])
    error_message = "SSH is open to the operator's addresses only, never to everyone."
  }
}

variable "wireguard_peers" {
  description = "Public addresses (/32, /128) of the other nodes; WireGuard comes only from them."
  type        = list(string)
  default     = []
}

variable "tang_clients" {
  description = "Public IPv4 (/32) of the main node, the only Tang client (ADR-0009 «Шифрование дисков»)."
  type        = list(string)
  default     = []
}
