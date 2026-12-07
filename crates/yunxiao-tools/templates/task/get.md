# {{ detail.task.subject.as_deref().unwrap_or("Work item") }}

`{{ detail.task.serial_number.as_deref().unwrap_or(detail.task.id.as_str()) }}`
{%- if let Some(status) = detail.task.status %} | Status: {{ status.display_name.as_deref().or(status.name.as_deref()).unwrap_or("unknown") }}{% endif -%}
{%- if let Some(category) = detail.task.category_id %} | Category: {{ category }}{% endif %}
{%- if let Some(space) = detail.task.space %}
Project: {{ space.name.as_deref().unwrap_or("unknown") }} (`{{ space.id.as_deref().unwrap_or("unknown") }}`)
{%- endif %}
{%- if let Some(assigned_to) = detail.task.assigned_to %}
Assignee: {{ assigned_to.name.as_deref().unwrap_or("unknown") }}
{%- endif %}

## Description
{{ detail.description.text }}

{% if !detail.task.custom_fields.is_empty() -%}
## Custom Fields
{% for field in detail.task.custom_fields %}
- {{ field.field_name.as_deref().or(field.field_id.as_deref()).unwrap_or("unknown") }}: {% for value in field.values %}{{ value.display_value.as_deref().or(value.identifier.as_deref()).unwrap_or("") }}{% if !loop.last %}, {% endif %}{% endfor %}
{%- endfor %}
{%- endif %}

## Comments
{% if detail.comments.is_empty() %}
No comments.
{%- else -%}
{%- for comment in detail.comments -%}
### {% if let Some(user) = comment.user %}{{ user.name.as_deref().unwrap_or(comment.id.as_str()) }}{% else %}{{ comment.id }}{% endif %}
{{ comment.content.text }}

{% endfor -%}
{% endif -%}

## Attachments
{% if detail.attachments.is_empty() %}
No attachments.
{%- else -%}
{%- for attachment in detail.attachments %}
- {% if mcp && attachment.media.is_image -%}
    {{ attachment.media.marker }}
  {%- else if let Some(url) = attachment.media.url -%}
    {%- if attachment.media.is_image %}![{{ attachment.media.alt }}]({{ url }}){% else %}[{{ attachment.media.alt }}]({{ url }}){% endif -%}
  {%- else -%}
    {{ attachment.media.alt }} (URL unavailable)
  {%- endif -%}
  {%- if let Some(size) = attachment.media.size_bytes %} ({{ size }} bytes){% endif %}
{%- endfor %}
{%- endif %}

## Relations
{% if detail.relations.work_items.is_empty() && detail.relations.external.is_empty() && detail.relations.test_cases.is_empty() %}
No relations.
{%- else -%}

{%- if !detail.relations.work_items.is_empty() %}
### Work Items
{% for relation in detail.relations.work_items %}
- [{{ relation.relation_type.as_deref().unwrap_or("UNKNOWN") }}] `{{ relation.resource_id }}`
  {%- if let Some(resolved) = relation.resolved -%}
    {%- if let Some(subject) = resolved.subject %}: {{ subject }}{% endif -%}
    {%- if let Some(status) = resolved.status %} | Status: {{ status.display_name.as_deref().or(status.name.as_deref()).unwrap_or("unknown") }}{% endif -%}
  {%- endif %}
{%- endfor %}
{%- endif %}

{%- if !detail.relations.external.is_empty() %}
### External Resources
{% for relation in detail.relations.external %}
- [{{ relation.category.as_deref().unwrap_or("UNKNOWN") }}] `{{ relation.business_id }}`
  {%- if let Some(project_id) = relation.project_id %} (Project: `{{ project_id }}`){% endif %}
{%- endfor %}
{%- endif %}

{%- if !detail.relations.test_cases.is_empty() %}
### Test Cases
{% for relation in detail.relations.test_cases %}
- `{{ relation.testcase_id }}`
  {%- if let Some(subject) = relation.subject %}: {{ subject }}{% endif -%}
  {%- if let Some(owner) = relation.owner_name %} | Owner: {{ owner }}{% endif %}
{%- endfor %}
{%- endif %}

{%- endif %}
