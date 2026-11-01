package activities

import (
	"context"
	"errors"
	"fmt"

	"github.com/jackc/pgx/v5"
)

// Active template versions (DEF-016, API migration 0030).
//
// Each template (organization + template_key) has an explicit active
// version in template_active_versions. New work that does not pin a version
// — plan steps and package stages without a pinned version, and schedules
// that follow the active version — binds it. Jobs keep the version they
// were created with.

// ActiveFirstOrderSQL orders the published versions of one template so the
// active version comes first, then the newest. Use it with
// `FROM rule_templates t` filtered to one organization and template_key;
// when no active row exists the newest published version wins, as before.
const ActiveFirstOrderSQL = `(t.id = (SELECT a.rule_template_id FROM template_active_versions a
		WHERE a.org_id = t.org_id AND a.template_key = t.template_key)) DESC NULLS LAST, t.version DESC`

// scheduleTemplateBinding is the template binding for a job a schedule
// starts now: the active version of the schedule's template when the
// schedule follows it (schedules.follow_active_version), else the version
// the schedule was created with (fallbackID/fallbackVersion).
func scheduleTemplateBinding(ctx context.Context, q rowQuerier, orgID, scheduleID, fallbackID int64, fallbackVersion int32) (int64, int32, error) {
	if scheduleID <= 0 {
		return fallbackID, fallbackVersion, nil
	}
	var id int64
	var version int32
	err := q.QueryRow(ctx, `
		SELECT t.id, t.version
		FROM schedules s
		JOIN rule_templates st ON st.id = s.rule_template_id
		JOIN rule_templates t ON t.org_id = st.org_id AND t.template_key = st.template_key AND t.published
		WHERE s.id = $1 AND s.org_id = $2 AND s.follow_active_version
		ORDER BY `+ActiveFirstOrderSQL+`
		LIMIT 1`, scheduleID, orgID).Scan(&id, &version)
	if errors.Is(err, pgx.ErrNoRows) {
		return fallbackID, fallbackVersion, nil
	}
	if err != nil {
		return 0, 0, fmt.Errorf("resolve active template for schedule %d: %w", scheduleID, err)
	}
	return id, version, nil
}
