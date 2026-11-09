package activities

import (
	"context"
	"errors"
	"fmt"

	"github.com/jackc/pgx/v5"
	"go.temporal.io/sdk/temporal"
)

// PythonModuleRef names one immutable version of a Python library module.
type PythonModuleRef struct {
	Module  string `json:"module"`
	Version string `json:"version"`
}

// LoadPythonModulesInput asks for module sources on behalf of the transform
// worker. OrgID scopes the lookup; when it is 0 the job's organization is used.
type LoadPythonModulesInput struct {
	OrgID   int64             `json:"orgId"`
	JobID   int64             `json:"jobId"`
	Modules []PythonModuleRef `json:"modules"`
}

// PythonModuleSource is one module version's code and its SHA-256 (hex).
type PythonModuleSource struct {
	Module  string `json:"module"`
	Version string `json:"version"`
	Source  string `json:"source"`
	SHA256  string `json:"sha256"`
}

// LoadPythonModulesOutput lists the versions found; missing ones are omitted.
type LoadPythonModulesOutput struct {
	Modules []PythonModuleSource `json:"modules"`
}

// LoadPythonModules reads library module sources (python_module_versions).
func (a *Activities) LoadPythonModules(ctx context.Context, in LoadPythonModulesInput) (LoadPythonModulesOutput, error) {
	out := LoadPythonModulesOutput{Modules: []PythonModuleSource{}}
	org := in.OrgID
	if org == 0 && in.JobID > 0 {
		err := a.d.DB.QueryRow(ctx, `SELECT org_id FROM jobs WHERE id = $1`, in.JobID).Scan(&org)
		if errors.Is(err, pgx.ErrNoRows) {
			return out, temporal.NewNonRetryableApplicationError(
				fmt.Sprintf("job %d not found", in.JobID), "NotFound", err)
		}
		if err != nil {
			return out, fmt.Errorf("resolve job organization: %w", err)
		}
	}
	if org == 0 {
		return out, temporal.NewNonRetryableApplicationError("orgId or jobId is required", "InvalidInput", nil)
	}
	for _, ref := range in.Modules {
		var m PythonModuleSource
		err := a.d.DB.QueryRow(ctx, `
			SELECT m.name, v.version, v.source, v.sha256
			  FROM python_module_versions v
			  JOIN python_modules m ON m.id = v.module_id
			 WHERE m.org_id = $1 AND m.name = $2 AND v.version = $3`,
			org, ref.Module, ref.Version,
		).Scan(&m.Module, &m.Version, &m.Source, &m.SHA256)
		if errors.Is(err, pgx.ErrNoRows) {
			continue
		}
		if err != nil {
			return out, fmt.Errorf("load python module %s@%s: %w", ref.Module, ref.Version, err)
		}
		out.Modules = append(out.Modules, m)
	}
	return out, nil
}
