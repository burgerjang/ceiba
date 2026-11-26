# infra: an example pack

This pack adds guards that refuse destructive Terraform, OpenTofu, Terragrunt, Kubernetes and Helm commands. Commands that only look, such as `terraform plan`, `kubectl get` and `helm template`, still run.

| Guard | Refuses |
|---|---|
| `no-terraform-destroy` | `destroy`, and `apply -destroy` |
| `no-terraform-auto-approve` | `apply -auto-approve` |
| `no-terraform-state-edit` | `taint`, `untaint`, `import`, and `state rm`, `mv`, `push`, `replace-provider` |
| `no-kubectl-delete` | `kubectl delete`, `drain` and `replace` |
| `no-kubectl-scale-to-zero` | `kubectl scale … --replicas=0` |
| `no-helm-change` | `helm install`, `upgrade`, `uninstall`, `delete` and `rollback` |

## Use it

```sh
mkdir -p ~/.ceiba/packs
cp -R examples/packs/infra ~/.ceiba/packs/infra
ceiba pack check
ceiba guard test 'terraform destroy'
```

New sessions get the guards. A session that is open keeps the rules it started with.

To drop one guard, name it in the `[disable]` table of a later pack. See [Writing a pack](../../../docs/packs.md).
