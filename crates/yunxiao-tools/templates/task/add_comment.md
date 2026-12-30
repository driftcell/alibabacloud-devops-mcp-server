# Comment Created

- Comment ID: `{{ result.comment_id }}`
- Work Item: `{{ result.work_item_id }}`
- Format: {{ result.format }}
{%- if let Some(parent) = result.parent_id %}
- Parent Comment: `{{ parent }}`
{%- endif %}

{{ result.content }}
