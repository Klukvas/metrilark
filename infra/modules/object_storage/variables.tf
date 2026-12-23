variable "prefix" {
  description = "Bucket name prefix of the environment."
  type        = string
}

variable "regions" {
  description = "S3 signing region per project: backup, exports, evidence, repo2."
  type        = map(string)
}
