import { providerFor } from "./capture-utils.js";

chrome.action.onClicked.addListener(async (tab) => {
  if (!tab.id || !providerFor(tab.url)) {
    await chrome.action.setBadgeText({ tabId: tab.id, text: "?" });
    await chrome.action.setTitle({ tabId: tab.id, title: "Open a Google Meet meeting or Teams web call first." });
    return;
  }
  await chrome.windows.create({
    url: chrome.runtime.getURL(`capture.html?tab=${tab.id}`),
    type: "popup", width: 900, height: 800, focused: true
  });
});
