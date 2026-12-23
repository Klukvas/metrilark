variable "name" {
  type = string
}

variable "location" {
  type = string
}

variable "image" {
  type = string
}

variable "labels" {
  type    = map(string)
  default = {}
}

variable "ssh_key_ids" {
  type = list(string)
}

variable "user_data" {
  type = string
}

variable "data_volume_gb" {
  description = "Data volume for the restored ClickHouse copy (64 GB of data, ADR-0009 «Риск dedicated»)."
  type        = number
}

variable "delete_by" {
  description = "UTC deadline, at most 24 h after creation, as YYYYMMDDtHHMMz (a Hetzner label value)."
  type        = string

  validation {
    condition     = can(regex("^[0-9]{8}t[0-9]{4}z$", var.delete_by))
    error_message = "delete_by is the UTC deadline as YYYYMMDDtHHMMz."
  }
}
