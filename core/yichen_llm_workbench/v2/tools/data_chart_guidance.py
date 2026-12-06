"""Task-oriented progressive disclosure for the fixed chart renderer."""

from core.shared.data_chart_contracts import chart_forms, render_input_schema


GUIDE_VERSION = 'workbench-chart-v1'
GUIDE = (
    'Use charts only when requested or needed by the task deliverable. Ordinary '
    'questions do not need this tool. Before rendering read the relevant guide; '
    'reuse it in the same task while its version is unchanged. Choose one chart '
    'that expresses the actual evidence; ask when required data is missing. '
    'Do not invent values, sources or relationships. Supply fixed data, never '
    'code, HTML, paths or animation. Render returns a task-owned PNG artifact, '
    'not a publication or automatic send. Reuse that artifact in the existing '
    'task delivery. Do not blindly retry an interrupted render.'
)


def read_guide(chart_type=None):
    forms = chart_forms()
    result = {'version': GUIDE_VERSION, 'guide': GUIDE}
    if chart_type is None:
        result['chart_types'] = [
            {'type': kind, 'name': form['name'], 'scope': form['notationScope']}
            for kind, form in forms.items()
        ]
    else:
        if chart_type not in forms:
            raise ValueError('Unknown chart type; read the chart navigation first.')
        schema = render_input_schema()['properties']['registration']
        selected = next(item['then']['properties']['data'] for item in schema.pop('allOf')
                        if item['if']['properties']['type']['const'] == chart_type)
        schema['properties']['type'] = {'const': chart_type}
        schema['properties']['data'] = selected
        result.update(chart_type=chart_type, form=forms[chart_type], registration_schema=schema)
    return result
