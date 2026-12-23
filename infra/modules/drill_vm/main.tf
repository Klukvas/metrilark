# The drill and hardware-replacement VM (4-09 S3; ADR-0008 п. 15, finding
# S-18): CCX33 by the hour, no provider backups or snapshots, its data volume
# left unformatted so the host puts LUKS on it (S13). It lives at most 24 h:
# created for a drill with drill_vm_enabled = true and destroyed by the drill
# runbook; the delete-by label records the deadline.
module "node" {
  source            = "../cloud_node"
  name              = var.name
  server_type       = "ccx33"
  location          = var.location
  image             = var.image
  firewall_selector = "drill"
  labels            = merge(var.labels, { role = "drill", "delete-by" = var.delete_by })
  ssh_key_ids       = var.ssh_key_ids
  user_data         = var.user_data
  protected         = false
}

resource "hcloud_volume" "data" {
  name      = "${var.name}-data"
  size      = var.data_volume_gb
  location  = var.location
  automount = false
  labels    = merge(var.labels, { role = "drill", "delete-by" = var.delete_by })
}

resource "hcloud_volume_attachment" "data" {
  volume_id = hcloud_volume.data.id
  server_id = module.node.id
  automount = false
}
