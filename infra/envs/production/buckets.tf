# Object Storage of this environment (4-09 S4, ADR-0008 п. 7).
module "object_storage" {
  source = "../../modules/object_storage"
  providers = {
    aws.backup   = aws.backup
    aws.exports  = aws.exports
    aws.evidence = aws.evidence
    aws.repo2    = aws.repo2
  }
  prefix  = "metrilark-${local.environment}"
  regions = var.s3_regions
}
