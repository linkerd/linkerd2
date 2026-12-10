{{- define "partials.debug" -}}
image: {{ printf "%s:%s" .Values.debugContainer.image.name (.Values.debugContainer.image.version | default .Values.linkerdVersion | toString) | quote }}
imagePullPolicy: {{.Values.debugContainer.image.pullPolicy | default .Values.imagePullPolicy | quote}}
name: linkerd-debug
terminationMessagePolicy: FallbackToLogsOnError
# some environments require probes, so we provide some infallible ones
livenessProbe:
    exec:
      command:
      - "true"
readinessProbe:
    exec:
      command:
      - "true"
{{- end -}}
