terraform {
  required_providers {
    aws = {
      source                = "hashicorp/aws"
      configuration_aliases = [aws.backup, aws.exports, aws.evidence, aws.repo2]
    }
  }
}
