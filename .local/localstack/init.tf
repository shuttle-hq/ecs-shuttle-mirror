terraform {
  required_version = "~>1.9.0"

  required_providers {
    aws = {
      source  = "hashicorp/aws"
      version = "~>5.96"
    }
  }

  backend "local" {}
}

provider "aws" {
  region = "eu-west-2"
}

locals {
  current_region        = data.aws_region.current.name
  current_partition     = data.aws_partition.current.partition
  current_account       = data.aws_caller_identity.current.account_id
  user_ecs_cluster_name = "local-user-cluster-fargate-1"
  default_ecr_lifecycle = jsonencode({
    "rules" : [
      {
        "rulePriority" : 1,
        "description" : "Keep only the most recent image, expire all others",
        "action" : {
          "type" : "expire"
        },
        "selection" : {
          "tagStatus" : "any",
          "countNumber" : 1,
          "countType" : "imageCountMoreThan"
        }
      }
    ]
  })
  codebuild_events_rule = jsonencode({
    source = ["aws.codebuild"]
    detail-type = [
      "CodeBuild Build Phase Change",
      "CodeBuild Build State Change",
    ]
  })
  ecs_events_rule = jsonencode({
    source = ["aws.ecs"]
    detail-type = [
      "ECS Service Action",
      "ECS Task State Change",
      "ECS Deployment State Change",
    ]
    detail = {
      clusterArn = [
        "arn:${local.current_partition}:ecs:${local.current_region}:${local.current_account}:cluster/${local.user_ecs_cluster_name}",
      ]
    }
  })
}

data "aws_region" "current" {}
data "aws_partition" "current" {}
data "aws_caller_identity" "current" {}

resource "aws_route53_zone" "local" {
  name = "local.shuttle.app"
  tags = {
    Environment = "Local"
  }
}

resource "aws_route53_record" "local_root_ipv4" {
  zone_id = aws_route53_zone.local.zone_id
  name    = "local.shuttle.app."
  type    = "A"
  ttl     = 300
  records = [
    "0.0.0.0",
  ]
}

resource "aws_route53_record" "local_root_ipv6" {
  zone_id = aws_route53_zone.local.zone_id
  name    = "local.shuttle.app."
  type    = "AAAA"
  ttl     = 300
  records = [
    "0000:0000:0000:0000:0000:ffff:0000:0000",
  ]
}

resource "aws_route53_record" "local_wildcard_ipv4" {
  zone_id = aws_route53_zone.local.zone_id
  name    = "*.local.shuttle.app."
  type    = "A"
  ttl     = 300
  records = [
    "10.30.50.7",
  ]
}

resource "aws_route53_record" "local_wildcard_ipv6" {
  zone_id = aws_route53_zone.local.zone_id
  name    = "*.local.shuttle.app."
  type    = "AAAA"
  ttl     = 300
  records = [
    "0000:0000:0000:0000:0000:ffff:0a1e:3207",
  ]
}

resource "aws_s3_bucket" "otel-data" {
  bucket        = "otel-data"
  force_destroy = true

  tags = {
    Name        = "OpenTelemetry Data"
    Environment = "Local"
  }
}

resource "aws_s3_bucket_versioning" "local-builder-archives-versioning" {
  bucket = aws_s3_bucket.local-builder-archives.id

  versioning_configuration {
    status = "Enabled"
  }
}

resource "aws_s3_bucket" "local-builder-archives" {
  bucket        = "local-builder-archives"
  force_destroy = true

  tags = {
    Name        = "Local Project Source Archives"
    Environment = "Local"
  }
}

resource "aws_rds_cluster" "control-rds-cluster-pg" {
  cluster_identifier = "control-rds-cluster-pg"
  engine             = "aurora-postgresql"
  database_name      = "control-rds"
  availability_zones = ["eu-west-2"]
  master_username    = "shuttle"
  master_password    = "shuttle"
  port               = 4515
}

resource "aws_rds_cluster_instance" "control-rds-instance" {
  identifier         = "control-rds"
  instance_class     = "db.t3.large"
  cluster_identifier = aws_rds_cluster.control-rds-cluster-pg.id
  engine             = aws_rds_cluster.control-rds-cluster-pg.engine
  engine_version     = aws_rds_cluster.control-rds-cluster-pg.engine_version
}

resource "aws_rds_cluster" "sharedpg-cluster" {
  cluster_identifier = "sharedpg-cluster"
  engine             = "aurora-postgresql"
  database_name      = "sharedpg-rds"
  availability_zones = ["eu-west-2"]
  master_username    = "shuttle"
  master_password    = "shuttle"
  port               = 4516
}

resource "aws_rds_cluster_instance" "sharedpg-instance" {
  identifier         = "sharedpg"
  instance_class     = "db.t3.large"
  cluster_identifier = aws_rds_cluster.sharedpg-cluster.id
  engine             = aws_rds_cluster.sharedpg-cluster.engine
  engine_version     = aws_rds_cluster.sharedpg-cluster.engine_version
}

resource "aws_ecs_cluster" "internal_ecs_cluster" {
  name = "shuttle-local-internal"

  tags = {
    Env              = "Local"
    InternalResource = "True"
  }

  setting {
    name  = "containerInsights"
    value = "enabled"
  }
}

resource "aws_ecs_cluster" "user_ecs_cluster" {
  name = local.user_ecs_cluster_name

  tags = {
    Env                = "Local"
    UserSharedResource = "True"
  }

  setting {
    name  = "containerInsights"
    value = "enabled"
  }
}

resource "aws_service_discovery_http_namespace" "app_internal" {
  count       = 5
  name        = "app.local.shuttle.internal"
  description = "Shuttle user project service connect"
  tags = {
    Env              = "Local"
    InternalResource = "True"
  }
}

resource "aws_ecr_repository" "cargo-chef" {
  name                 = "cargo-chef"
  image_tag_mutability = "MUTABLE"

  image_scanning_configuration {
    scan_on_push = true
  }
}

resource "aws_ecr_repository" "runtime-base" {
  name                 = "runtime-base"
  image_tag_mutability = "MUTABLE"

  image_scanning_configuration {
    scan_on_push = true
  }
}

resource "aws_ecr_lifecycle_policy" "cargo-chef" {
  repository = aws_ecr_repository.cargo-chef.name
  policy     = local.default_ecr_lifecycle
}

resource "aws_ecr_lifecycle_policy" "runtime-base" {
  repository = aws_ecr_repository.runtime-base.name
  policy     = local.default_ecr_lifecycle
}

resource "aws_cloudwatch_event_archive" "ecs-events-archive" {
  name             = "ecs-events-debugging"
  event_source_arn = format("arn:aws:events:eu-west-2:%s:event-bus/default", data.aws_caller_identity.current.account_id)
  retention_days   = 30
  event_pattern    = local.ecs_events_rule
}

resource "aws_cloudwatch_event_archive" "codebuild-events-archive" {
  name             = "codebuild-events-debugging"
  event_source_arn = format("arn:aws:events:eu-west-2:%s:event-bus/default", data.aws_caller_identity.current.account_id)
  retention_days   = 30
  event_pattern    = local.codebuild_events_rule
}

resource "aws_cloudwatch_event_rule" "local-ecs-events" {
  name          = "local-ecs-events-rule"
  description   = "Capture ECS events for processing"
  event_pattern = local.ecs_events_rule
  tags = {
    Env = "local"
  }
}

resource "aws_cloudwatch_event_rule" "local-codebuild-events" {
  name          = "local-codebuild-events-rule"
  description   = "Capture CodeBuild events for processing"
  event_pattern = local.codebuild_events_rule
  tags = {
    Env = "Local"
  }
}

resource "aws_sqs_queue" "local-ecs-events-queue" {
  name = "ecs-events"

  tags = {
    Env = "Local"
  }

  # receive wait time reference:
  # https://docs.aws.amazon.com/AWSSimpleQueueService/latest/SQSDeveloperGuide/sqs-short-and-long-polling.html
  receive_wait_time_seconds = 5

  # retention period reference:
  # https://docs.aws.amazon.com/AWSSimpleQueueService/latest/SQSDeveloperGuide/sqs-configure-queue-parameters.html
  message_retention_seconds = 600 # ten minutes (so we don't hog resources locally)

  # visibility timeout reference:
  # https://docs.aws.amazon.com/AWSSimpleQueueService/latest/SQSDeveloperGuide/sqs-visibility-timeout.html
  visibility_timeout_seconds = 30
}

resource "aws_sqs_queue" "local-codebuild-events-queue" {
  name = "codebuild-events"

  tags = {
    Env = "Local"
  }

  # receive wait time reference:
  # https://docs.aws.amazon.com/AWSSimpleQueueService/latest/SQSDeveloperGuide/sqs-short-and-long-polling.html
  receive_wait_time_seconds = 5

  # retention period reference:
  # https://docs.aws.amazon.com/AWSSimpleQueueService/latest/SQSDeveloperGuide/sqs-configure-queue-parameters.html
  message_retention_seconds = 600 # ten minutes (so we don't hog resources locally)

  # visibility timeout reference:
  # https://docs.aws.amazon.com/AWSSimpleQueueService/latest/SQSDeveloperGuide/sqs-visibility-timeout.html
  visibility_timeout_seconds = 30
}

resource "aws_sqs_queue" "local-unhandled-ecs-events-queue" {
  name = "unhandled-ecs-events"

  tags = {
    Env = "Local"
  }

  # receive wait time reference:
  # https://docs.aws.amazon.com/AWSSimpleQueueService/latest/SQSDeveloperGuide/sqs-short-and-long-polling.html
  receive_wait_time_seconds = 5

  # retention period reference:
  # https://docs.aws.amazon.com/AWSSimpleQueueService/latest/SQSDeveloperGuide/sqs-configure-queue-parameters.html
  message_retention_seconds = 28800 # 8 hours (just discard events after 1 "work day")

  # visibility timeout reference:
  # https://docs.aws.amazon.com/AWSSimpleQueueService/latest/SQSDeveloperGuide/sqs-visibility-timeout.html
  visibility_timeout_seconds = 30
}

resource "aws_sqs_queue" "local-unhandled-codebuild-events-queue" {
  name = "unhandled-codebuild-events"

  tags = {
    Env = "Local"
  }

  # receive wait time reference:
  # https://docs.aws.amazon.com/AWSSimpleQueueService/latest/SQSDeveloperGuide/sqs-short-and-long-polling.html
  receive_wait_time_seconds = 5

  # retention period reference:
  # https://docs.aws.amazon.com/AWSSimpleQueueService/latest/SQSDeveloperGuide/sqs-configure-queue-parameters.html
  message_retention_seconds = 28800 # 8 hours (just discard events after 1 "work day")

  # visibility timeout reference:
  # https://docs.aws.amazon.com/AWSSimpleQueueService/latest/SQSDeveloperGuide/sqs-visibility-timeout.html
  visibility_timeout_seconds = 30
}

resource "aws_sqs_queue" "local-mail-events-queue" {
  name = "mail-events"

  tags = {
    Env = "Local"
  }

  # receive wait time reference:
  # https://docs.aws.amazon.com/AWSSimpleQueueService/latest/SQSDeveloperGuide/sqs-short-and-long-polling.html
  receive_wait_time_seconds = 5

  # retention period reference:
  # https://docs.aws.amazon.com/AWSSimpleQueueService/latest/SQSDeveloperGuide/sqs-configure-queue-parameters.html
  message_retention_seconds = 600 # ten minutes (so we don't hog resources locally)

  # visibility timeout reference:
  # https://docs.aws.amazon.com/AWSSimpleQueueService/latest/SQSDeveloperGuide/sqs-visibility-timeout.html
  visibility_timeout_seconds = 30
}

resource "aws_sqs_queue_redrive_policy" "local-ecs-events-queue-redrive-policy" {
  queue_url = aws_sqs_queue.local-ecs-events-queue.url

  redrive_policy = jsonencode({
    maxReceiveCount     = 5
    deadLetterTargetArn = aws_sqs_queue.local-unhandled-ecs-events-queue.arn
  })
}

resource "aws_sqs_queue_redrive_policy" "local-codebuild-events-queue-redrive-policy" {
  queue_url = aws_sqs_queue.local-codebuild-events-queue.url

  redrive_policy = jsonencode({
    maxReceiveCount     = 5
    deadLetterTargetArn = aws_sqs_queue.local-unhandled-codebuild-events-queue.arn
  })
}

resource "aws_sqs_queue_redrive_allow_policy" "local-unhandled-ecs-events-queue-redrive-allow-policy" {
  queue_url = aws_sqs_queue.local-unhandled-ecs-events-queue.url

  redrive_allow_policy = jsonencode({
    redrivePermission = "byQueue",
    sourceQueueArns = [
      aws_sqs_queue.local-ecs-events-queue.arn,
    ]
  })
}

resource "aws_sqs_queue_redrive_allow_policy" "local-unhandled-codebuild-events-queue-redrive-allow-policy" {
  queue_url = aws_sqs_queue.local-unhandled-codebuild-events-queue.url

  redrive_allow_policy = jsonencode({
    redrivePermission = "byQueue",
    sourceQueueArns = [
      aws_sqs_queue.local-codebuild-events-queue.arn,
    ]
  })
}

resource "aws_cloudwatch_event_target" "local-ecs-events-target" {
  target_id = aws_sqs_queue.local-ecs-events-queue.name
  arn       = aws_sqs_queue.local-ecs-events-queue.arn
  rule      = aws_cloudwatch_event_rule.local-ecs-events.name

  dead_letter_config {
    arn = aws_sqs_queue.local-unhandled-ecs-events-queue.arn
  }

  retry_policy {
    # locally, don't retry past the 5th
    # attempt so we don't hog resources
    maximum_retry_attempts = 5

    # the amount of time an event is held
    # in the asynchronous event queue
    maximum_event_age_in_seconds = 86400
  }
}

resource "aws_cloudwatch_event_target" "local-codebuild-events-target" {
  target_id = aws_sqs_queue.local-codebuild-events-queue.name
  arn       = aws_sqs_queue.local-codebuild-events-queue.arn
  rule      = aws_cloudwatch_event_rule.local-codebuild-events.name

  dead_letter_config {
    arn = aws_sqs_queue.local-unhandled-codebuild-events-queue.arn
  }

  retry_policy {
    # locally, don't retry past the 5th
    # attempt so we don't hog resources
    maximum_retry_attempts = 5

    # the amount of time an event is held
    # in the asynchronous event queue
    maximum_event_age_in_seconds = 86400
  }
}
