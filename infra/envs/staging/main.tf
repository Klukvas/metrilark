# Staging (4-09): its own Hetzner projects, state and age recipients, apart
# from production. Both nodes are Hetzner Cloud servers that live for 6-01
# and the drills (D-2); production's main node is the dedicated AX42.
locals {
  environment = "staging"
  location    = "hel1"
  image       = "debian-13"
  user_data   = file("${path.module}/../../hosts/cloud-init.yaml")
  labels      = { environment = local.environment }
}

resource "hcloud_ssh_key" "operator" {
  name       = "${local.environment}-operator"
  public_key = var.operator_ssh_public_key
}

module "main_node" {
  source            = "../../modules/cloud_node"
  name              = "${local.environment}-main"
  server_type       = "ccx33"
  location          = local.location
  image             = local.image
  firewall_selector = "main"
  labels            = merge(local.labels, { role = "main" })
  ssh_key_ids       = [hcloud_ssh_key.operator.id]
  user_data         = local.user_data
  protected         = false
}

module "secondary_node" {
  source            = "../../modules/cloud_node"
  name              = "${local.environment}-secondary"
  server_type       = "cx43"
  location          = local.location
  image             = local.image
  firewall_selector = "secondary"
  labels            = merge(local.labels, { role = "secondary" })
  ssh_key_ids       = [hcloud_ssh_key.operator.id]
  user_data         = local.user_data
  protected         = false
}

module "main_firewall" {
  source          = "../../modules/firewall"
  name            = "${local.environment}-main"
  selector        = "main"
  public_web      = true
  operator_cidrs  = var.operator_cidrs
  wireguard_peers = ["${module.secondary_node.ipv4}/32", module.secondary_node.ipv6_network]
}

module "secondary_firewall" {
  source          = "../../modules/firewall"
  name            = "${local.environment}-secondary"
  selector        = "secondary"
  public_web      = true
  operator_cidrs  = var.operator_cidrs
  wireguard_peers = ["${module.main_node.ipv4}/32", module.main_node.ipv6_network]
  tang_clients    = ["${module.main_node.ipv4}/32"]
}

module "drill_firewall" {
  source         = "../../modules/firewall"
  name           = "${local.environment}-drill"
  selector       = "drill"
  public_web     = false
  operator_cidrs = var.operator_cidrs
}

module "drill_vm" {
  source         = "../../modules/drill_vm"
  count          = var.drill_vm_enabled ? 1 : 0
  name           = "${local.environment}-drill"
  location       = local.location
  image          = local.image
  labels         = local.labels
  ssh_key_ids    = [hcloud_ssh_key.operator.id]
  user_data      = local.user_data
  data_volume_gb = 160
  delete_by      = var.drill_vm_delete_by
}

module "dns" {
  source             = "../../modules/dns"
  providers          = { hcloud = hcloud.dns }
  zone               = var.dns_zone
  protected          = false
  main_ipv4          = module.main_node.ipv4
  main_ipv6          = module.main_node.ipv6_address
  secondary_ipv4     = module.secondary_node.ipv4
  secondary_ipv6     = module.secondary_node.ipv6_address
  status_page_target = var.status_page_target
}
