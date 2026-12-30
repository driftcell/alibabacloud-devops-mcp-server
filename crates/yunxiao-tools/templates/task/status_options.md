# Status Options: {% if let Some(serial) = options.serial_number %}{{ serial }}{% else %}{{ options.work_item_id }}{% endif %}

{%- if let Some(current) = options.current_status %}
Current: {{ current.display_name.as_deref().or(current.name.as_deref()).unwrap_or("unknown") }} (`{{ current.id.as_deref().unwrap_or("unknown") }}`)
{%- endif %}
{%- if let Some(workflow) = options.workflow_name %}
Workflow: {{ workflow }}
{%- endif %}

| 状态名称 | 状态 ID | 标记 |
| --- | --- | --- |
{%- for s in options.statuses %}
| {{ s.display_name }} | `{{ s.id }}` | {% if s.is_current %}当前{% endif %}{% if s.is_current && s.is_default %}、{% endif %}{% if s.is_default %}默认{% endif %} |
{%- endfor %}

`task.update_status` 的 `status` 可传上表中的状态名称或状态 ID。以上为工作流全部状态，实际流转仍受云效流转规则（流转矩阵、必填字段、权限等）约束。
