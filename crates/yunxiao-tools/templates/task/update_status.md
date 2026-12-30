# Status Update: {% if let Some(serial) = result.serial_number %}{{ serial }}{% else %}{{ result.work_item_id }}{% endif %}

- Previous: {% if let Some(prev) = result.previous_status %}{{ prev.display_name.as_deref().or(prev.name.as_deref()).unwrap_or("unknown") }}{% else %}unknown{% endif %}
- Target: {{ result.target_status.display_name.as_deref().or(result.target_status.name.as_deref()).unwrap_or("unknown") }} (`{{ result.target_status.id.as_deref().unwrap_or("") }}`)
- Current (re-read): {% if let Some(current) = result.current_status %}{{ current.display_name.as_deref().or(current.name.as_deref()).unwrap_or("unknown") }}{% else %}unknown{% endif %}
- Applied: {{ result.status_applied }}
{%- if !result.written_fields.is_empty() %}

## Written Custom Fields
{%- for field in result.written_fields %}
- {{ field.field_name.as_deref().unwrap_or(field.field_id.as_str()) }} (`{{ field.field_id }}`): {{ field.value_preview.as_deref().unwrap_or("(not found in re-read values)") }}
{%- endfor %}
{%- endif %}
