package batch

import (
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"io"
	"os"
	"path"
	"regexp"
	"strconv"
	"strings"
)

// Package is the pinned internal form every manifest version is translated
// to at admission (product plan P1, "Package and dependency contract").
// Execution reads only this form; the archive's manifest.json is kept as
// evidence. A v1 manifest keeps its semantics exactly: array order when no
// stage declares dependsOn, a DAG over dependsOn otherwise. A v2 manifest's
// requires/provides are resolved to in-package edges here, so both versions
// reach BatchWorkflow as the same list of files with dependsOn edges.
type Package struct {
	// ManifestVersion is the version the archive declared (1 or 2).
	ManifestVersion int `json:"manifestVersion"`
	// PackageKey is v2 packageKey or v1 batchId.
	PackageKey string `json:"packageKey,omitempty"`
	// Plan is the plan release a v2 manifest names, bound at admission.
	Plan *PlanRef `json:"plan,omitempty"`
	// OnFailure is the package default (v1 onStageFailure; v2 "stop").
	OnFailure string        `json:"onFailure"`
	Files     []PackageFile `json:"files"`
	// External lists v2 requirements no file in this package provides. A
	// plan archive leaves them to the plan's step dependencies; a
	// standalone package refuses them (RequireSelfContained).
	External []ExternalRequirement `json:"external,omitempty"`
}

// PackageFile is one file execution in a package.
type PackageFile struct {
	ID   string `json:"id"`
	Path string `json:"path"`
	// SHA256 is the declared (v2) content digest until VerifyFiles fills in
	// the verified digest of the archive entry, for every version.
	SHA256   string          `json:"sha256,omitempty"`
	Template TemplatePin     `json:"template"`
	Requires []DependencyRef `json:"requires,omitempty"`
	Provides []DependencyRef `json:"provides,omitempty"`
	// DependsOn are the in-package edges (file ids): v1 dependsOn, or the
	// providers of a v2 file's requirements.
	DependsOn []string `json:"dependsOn,omitempty"`
	// OnFailure is the effective policy for this file: stop | continue.
	OnFailure string `json:"onFailure"`
}

// TemplatePin names the template a file runs with. Version 0 means "the
// latest published version at admission" (v1); v2 always pins a version.
// Digest, when given, must equal the bound version's digest.
type TemplatePin struct {
	Key     string `json:"key"`
	Version int    `json:"version,omitempty"`
	Digest  string `json:"digest,omitempty"`
}

// PlanRef names a plan release by key and version.
type PlanRef struct {
	Key     string `json:"key"`
	Version string `json:"version"`
}

// DependencyRef is a dependency key at a version.
type DependencyRef struct {
	Key     string `json:"key"`
	Version string `json:"version"`
}

func (d DependencyRef) String() string { return d.Key + "@" + d.Version }

// ExternalRequirement is a v2 requirement not provided inside the package.
type ExternalRequirement struct {
	FileID string        `json:"fileId"`
	Ref    DependencyRef `json:"ref"`
}

// ManifestV2 is the version 2 manifest document.
type ManifestV2 struct {
	Version    int            `json:"version"`
	PackageKey string         `json:"packageKey"`
	Plan       *PlanRef       `json:"plan,omitempty"`
	Files      []ManifestFile `json:"files"`
}

// ManifestFile is one entry of a v2 manifest.
type ManifestFile struct {
	ID        string          `json:"id"`
	Path      string          `json:"path"`
	SHA256    string          `json:"sha256"`
	Template  *TemplatePin    `json:"template"`
	Requires  []DependencyRef `json:"requires,omitempty"`
	Provides  []DependencyRef `json:"provides,omitempty"`
	OnFailure string          `json:"onFailure,omitempty"`
}

var (
	hexDigest  = regexp.MustCompile(`^[0-9a-f]{64}$`)
	safeVer    = regexp.MustCompile(`^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$`)
	planVerNum = regexp.MustCompile(`^[1-9][0-9]{0,8}$`)
)

// ParsePackage reads manifest.json of any supported version and translates
// it to the pinned internal form. Unknown versions are rejected.
func ParsePackage(raw []byte) (*Package, error) { return parsePackage(raw, ParseManifest) }

// ParsePlanPackage is ParsePackage for an archive run against a plan, where a
// v1 stage may omit templateKey: the run then takes the template from an
// override or from the step's default. v2 files always pin their template.
func ParsePlanPackage(raw []byte) (*Package, error) { return parsePackage(raw, ParsePlanManifest) }

func parsePackage(raw []byte, parseV1 func([]byte) (*Manifest, error)) (*Package, error) {
	var head struct {
		Version json.RawMessage `json:"version"`
	}
	if err := json.Unmarshal(raw, &head); err != nil {
		return nil, fmt.Errorf("manifest json: %w", err)
	}
	switch v := strings.TrimSpace(string(head.Version)); v {
	case "1":
		m, err := parseV1(raw)
		if err != nil {
			return nil, err
		}
		return m.Package(), nil
	case "2":
		m, err := ParseManifestV2(raw)
		if err != nil {
			return nil, err
		}
		return m.Package()
	case "":
		return nil, fmt.Errorf("manifest version is required (1 or 2)")
	default:
		return nil, fmt.Errorf("unsupported manifest version %s (want 1 or 2)", v)
	}
}

// Package translates a validated v1 manifest. Nothing is invented: v1 has
// no checksums, template versions or dependency keys, so those stay empty
// and the template resolves to its latest published version at admission.
func (m *Manifest) Package() *Package {
	p := &Package{ManifestVersion: 1, PackageKey: m.BatchID, OnFailure: m.OnStageFailure}
	if p.OnFailure == "" {
		p.OnFailure = "stop"
	}
	for _, s := range m.Stages {
		p.Files = append(p.Files, PackageFile{
			ID:        s.ID,
			Path:      s.File,
			Template:  TemplatePin{Key: s.TemplateKey},
			DependsOn: append([]string(nil), s.DependsOn...),
			OnFailure: m.EffectiveOnFailure(s),
		})
	}
	return p
}

// ParseManifestV2 unmarshals and validates a version 2 manifest.
func ParseManifestV2(raw []byte) (*ManifestV2, error) {
	var m ManifestV2
	decoder := json.NewDecoder(bytes.NewReader(raw))
	decoder.DisallowUnknownFields()
	if err := decoder.Decode(&m); err != nil {
		return nil, fmt.Errorf("manifest json: %w", err)
	}
	if err := decoder.Decode(&struct{}{}); err != io.EOF {
		return nil, fmt.Errorf("manifest json: trailing content")
	}
	if err := m.Validate(); err != nil {
		return nil, err
	}
	return &m, nil
}

// Validate checks a v2 manifest's fields, normalizing digests to lower-case
// hex and onFailure to stop|continue. Graph checks happen in Package.
func (m *ManifestV2) Validate() error {
	if m.Version != 2 {
		return fmt.Errorf("unsupported manifest version %d (want 2)", m.Version)
	}
	if !safeStageID.MatchString(m.PackageKey) {
		return fmt.Errorf("packageKey %q is required: letters, digits, '.', '_' or '-'", m.PackageKey)
	}
	if m.Plan != nil {
		if !safeStageID.MatchString(m.Plan.Key) {
			return fmt.Errorf("plan.key %q is not a valid key", m.Plan.Key)
		}
		if !planVerNum.MatchString(m.Plan.Version) {
			return fmt.Errorf("plan.version %q must be a published plan version number, e.g. \"1\"", m.Plan.Version)
		}
	}
	if len(m.Files) == 0 {
		return fmt.Errorf("manifest files must be non-empty")
	}
	ids := map[string]struct{}{}
	paths := map[string]string{}
	for i := range m.Files {
		f := &m.Files[i]
		if !safeStageID.MatchString(f.ID) {
			return fmt.Errorf("files[%d].id %q is required and must be a safe path component", i, f.ID)
		}
		if _, dup := ids[f.ID]; dup {
			return fmt.Errorf("duplicate file id %q", f.ID)
		}
		ids[f.ID] = struct{}{}
		if err := ValidateRelPath(f.Path); err != nil {
			return fmt.Errorf("files[%d].path: %w", i, err)
		}
		clean := path.Clean(strings.ReplaceAll(strings.TrimSpace(f.Path), "\\", "/"))
		if clean == "manifest.json" {
			return fmt.Errorf("files[%d].path cannot be manifest.json", i)
		}
		if other, dup := paths[clean]; dup {
			return fmt.Errorf("files %q and %q name the same path %q", other, f.ID, clean)
		}
		paths[clean] = f.ID
		digest, err := normalizeDigest(f.SHA256)
		if err != nil {
			return fmt.Errorf("files[%d].sha256: %w", i, err)
		}
		f.SHA256 = digest
		if f.Template == nil || strings.TrimSpace(f.Template.Key) == "" {
			return fmt.Errorf("files[%d].template.key is required", i)
		}
		if f.Template.Version < 1 {
			return fmt.Errorf("files[%d].template.version must pin a published version (>= 1)", i)
		}
		if f.Template.Digest != "" {
			d, err := normalizeDigest(f.Template.Digest)
			if err != nil {
				return fmt.Errorf("files[%d].template.digest: %w", i, err)
			}
			f.Template.Digest = d
		}
		onFail := strings.ToLower(strings.TrimSpace(f.OnFailure))
		switch onFail {
		case "":
			onFail = "stop"
		case "stop", "continue":
		default:
			return fmt.Errorf("files[%d].onFailure must be stop|continue, got %q", i, f.OnFailure)
		}
		f.OnFailure = onFail
		if err := validateRefs(f.Requires, fmt.Sprintf("files[%d].requires", i)); err != nil {
			return err
		}
		if err := validateRefs(f.Provides, fmt.Sprintf("files[%d].provides", i)); err != nil {
			return err
		}
	}
	return nil
}

func validateRefs(refs []DependencyRef, field string) error {
	seen := map[DependencyRef]struct{}{}
	for j, r := range refs {
		if !safeStageID.MatchString(r.Key) {
			return fmt.Errorf("%s[%d].key %q is not a valid key", field, j, r.Key)
		}
		if !safeVer.MatchString(r.Version) {
			return fmt.Errorf("%s[%d].version %q is required: letters, digits, '.', '_' or '-'", field, j, r.Version)
		}
		if _, dup := seen[r]; dup {
			return fmt.Errorf("%s lists %s twice", field, r)
		}
		seen[r] = struct{}{}
	}
	return nil
}

// normalizeDigest accepts 64 hex characters, optionally prefixed "sha256:",
// and returns them lower-cased without the prefix.
func normalizeDigest(s string) (string, error) {
	d := strings.ToLower(strings.TrimSpace(s))
	d = strings.TrimPrefix(d, "sha256:")
	if !hexDigest.MatchString(d) {
		return "", fmt.Errorf("want a sha256 hex digest, got %q", s)
	}
	return d, nil
}

// Package translates a validated v2 manifest. Each requirement resolves to
// the one file in the package that provides exactly that key and version.
// Two providers of the same key and version are ambiguous and rejected;
// a provider of the same key at another version is a version mismatch, not a
// match; a requirement nothing in the package provides is recorded as
// external. The resolved edges must form a DAG.
func (m *ManifestV2) Package() (*Package, error) {
	p := &Package{ManifestVersion: 2, PackageKey: m.PackageKey, Plan: m.Plan, OnFailure: "stop"}
	providers := map[DependencyRef]string{}
	providedVersions := map[string][]string{}
	for _, f := range m.Files {
		for _, r := range f.Provides {
			if other, dup := providers[r]; dup {
				return nil, fmt.Errorf("files %q and %q both provide %s; a requirement must resolve to exactly one provider", other, f.ID, r)
			}
			providers[r] = f.ID
			providedVersions[r.Key] = append(providedVersions[r.Key], r.Version)
		}
	}
	for _, f := range m.Files {
		pf := PackageFile{
			ID: f.ID, Path: f.Path, SHA256: f.SHA256, Template: *f.Template,
			Requires:  append([]DependencyRef(nil), f.Requires...),
			Provides:  append([]DependencyRef(nil), f.Provides...),
			OnFailure: f.OnFailure,
		}
		edges := map[string]struct{}{}
		for _, r := range f.Requires {
			provider, ok := providers[r]
			switch {
			case ok && provider == f.ID:
				return nil, fmt.Errorf("file %q requires %s, which it provides itself", f.ID, r)
			case ok:
				if _, dup := edges[provider]; !dup {
					edges[provider] = struct{}{}
					pf.DependsOn = append(pf.DependsOn, provider)
				}
			case len(providedVersions[r.Key]) > 0:
				return nil, fmt.Errorf("file %q requires %s but this package provides %s only at version %s",
					f.ID, r, r.Key, strings.Join(providedVersions[r.Key], ", "))
			default:
				p.External = append(p.External, ExternalRequirement{FileID: f.ID, Ref: r})
			}
		}
		p.Files = append(p.Files, pf)
	}
	nodes := make([]ManifestStage, 0, len(p.Files))
	for _, f := range p.Files {
		nodes = append(nodes, ManifestStage{ID: f.ID, DependsOn: f.DependsOn})
	}
	if err := validateDependsOnDAG(nodes); err != nil {
		return nil, fmt.Errorf("requires/provides: %w", err)
	}
	return p, nil
}

// UsesDependsOn reports whether any file has an in-package edge. When false
// files run sequentially in manifest order, as v1 always has.
func (p *Package) UsesDependsOn() bool {
	for _, f := range p.Files {
		if len(f.DependsOn) > 0 {
			return true
		}
	}
	return false
}

// RequireSelfContained rejects requirements no file in the package provides.
// Satisfying them from earlier packages (cross-package gating) is not
// implemented; refusing is safer than starting without the prerequisite.
func (p *Package) RequireSelfContained() error {
	if len(p.External) == 0 {
		return nil
	}
	parts := make([]string, 0, len(p.External))
	for _, e := range p.External {
		parts = append(parts, fmt.Sprintf("%s requires %s", e.FileID, e.Ref))
	}
	return fmt.Errorf("no file in this package provides: %s; prerequisites from earlier packages are not supported yet",
		strings.Join(parts, "; "))
}

// PlanVersion is the plan reference's version as a number (validated).
func (r *PlanRef) PlanVersion() int {
	n, _ := strconv.Atoi(r.Version)
	return n
}

// LookupFile finds a manifest path among unpacked archive entries.
func LookupFile(files map[string]string, p string) (string, bool) {
	p = strings.ReplaceAll(strings.TrimSpace(p), "\\", "/")
	if abs, ok := files[p]; ok {
		return abs, true
	}
	abs, ok := files[path.Clean(p)]
	return abs, ok
}

// VerifyFiles checks every file the package names against the unpacked
// archive before anything is staged: each must exist, and a declared v2
// digest must match the entry's content. The verified digest is recorded on
// every file (v1 included) so the binding pins the exact content admitted.
func (p *Package) VerifyFiles(files map[string]string) error {
	var missing []string
	for i := range p.Files {
		f := &p.Files[i]
		abs, ok := LookupFile(files, f.Path)
		if !ok {
			missing = append(missing, fmt.Sprintf("%s (%s)", f.Path, f.ID))
			continue
		}
		got, err := fileSHA256(abs)
		if err != nil {
			return fmt.Errorf("hash %s: %w", f.Path, err)
		}
		if f.SHA256 != "" && f.SHA256 != got {
			return fmt.Errorf("file %q (%s) has sha256 %s but the manifest declares %s", f.ID, f.Path, got, f.SHA256)
		}
		f.SHA256 = got
	}
	if len(missing) > 0 {
		return fmt.Errorf("files named in the manifest are missing from the archive: %s", strings.Join(missing, ", "))
	}
	return nil
}

func fileSHA256(abs string) (string, error) {
	f, err := os.Open(abs)
	if err != nil {
		return "", err
	}
	defer f.Close()
	h := sha256.New()
	if _, err := io.Copy(h, f); err != nil {
		return "", err
	}
	return hex.EncodeToString(h.Sum(nil)), nil
}
