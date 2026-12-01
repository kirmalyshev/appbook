# Security

## Report a vulnerability

Use GitHub's private vulnerability reporting for this repository. Open the **Security** tab,
then select **Report a vulnerability**. Do not open a public issue for a vulnerability.

Include the affected commit, the command you ran, and the operating system. Do not include
secrets, private app data, or private repository paths in the report.

## Trust model

appbook runs on your computer with your user's rights. It reads `appbook.yaml`, writes in the
selected product data folder, downloads public App Store data, and captures public web pages in
Chromium. It does not log in to a service and it does not need secrets.

Treat URLs and file globs in `appbook.yaml` as instructions to your local copy of appbook. A
competitor URL can make Chromium connect to that host. An image URL can make appbook download
that image. A board file is local content that Chromium renders.

Keep product answers and captures in the product's own project. Do not commit secrets,
customer data, private screenshots, or personal information to this repository.

## Supported versions

Only the current `main` branch receives security fixes.
