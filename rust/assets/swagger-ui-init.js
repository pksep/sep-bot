window.onload = function () {
  window.ui = SwaggerUIBundle({
    url: '/api/docs-json',
    dom_id: '#swagger-ui',
    deepLinking: true,
    presets: [SwaggerUIBundle.presets.apis, SwaggerUIStandalonePreset],
    plugins: [SwaggerUIBundle.plugins.DownloadUrl],
    layout: 'StandaloneLayout',
    withCredentials: true,
    persistAuthorization: true,
    requestInterceptor: request => {
      request.credentials = 'include';
      return request;
    }
  });
};
