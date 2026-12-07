## Projects
{% if detailed %}
Total {{ overview.pagination.total }} projects (Page {{ overview.pagination.page }}/{{ overview.pagination.total_pages}})
{% endif %}
{%- for project in overview.projects %}
- {% if let Some(code) = project.custom_code %}**{{ code }}** {% endif %}{{ project.name }} (`{{ project.id }}`)
  {%- if let Some(status) = project.status %} | Status: {{ status.name }}{% endif -%}
  {%- if let Some(stats) = project.stats %} | Assigned: {{ stats.assigned_work_items }}, Created: {{ stats.created_work_items }}{% endif %}
{%- else %}
No projects.
{%- endfor %}
