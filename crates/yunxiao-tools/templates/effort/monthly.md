## Effort Report: {{ report.month }}
Period: {{ report.start_date }} to {{ report.end_date }}
Total: {{ report.total_hours }}h ({{ report.record_count }} records)

| Date | Hours | Records |
|---|---:|---:|
{%- for day in report.days %}
| {{ day.date }} | {{ day.total_hours }} | {{ day.record_count }} |
{%- endfor %}

{%- if detailed %}

## Details
{%- for day in report.days %}
{%- if day.record_count > 0 %}

### {{ day.date }}
{%- for record in day.records %}
- {% if let Some(serial) = record.serial_number %}[`{{ serial }}`] {% endif -%}
  **{{ record.hours }}h**
  {%- if let Some(work_type) = record.work_type %} | {{ work_type }}{% endif -%}
  {%- if let Some(subject) = record.subject %} | {{ subject }}{% endif -%}
  {%- if let Some(desc) = record.description -%}
    {%- if !desc.is_empty() %} - {{ desc }}{% endif -%}
  {%- endif %}
{%- endfor %}
{%- endif %}
{%- endfor %}
{%- endif %}
