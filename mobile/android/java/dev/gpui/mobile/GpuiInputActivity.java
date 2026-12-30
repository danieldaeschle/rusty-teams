package dev.gpui.mobile;

import android.app.Dialog;
import android.app.NativeActivity;
import android.content.pm.PackageManager;
import android.graphics.Color;
import android.graphics.Insets;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.text.Editable;
import android.text.InputType;
import android.text.Selection;
import android.text.TextWatcher;
import android.view.Gravity;
import android.view.KeyEvent;
import android.view.View;
import android.view.ViewGroup;
import android.view.WindowInsets;
import android.view.inputmethod.BaseInputConnection;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputConnection;
import android.view.inputmethod.InputConnectionWrapper;
import android.view.inputmethod.InputMethodManager;
import android.util.Base64;
import android.webkit.CookieManager;
import android.webkit.JavascriptInterface;
import android.webkit.WebResourceRequest;
import android.webkit.WebSettings;
import android.webkit.WebStorage;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.Button;
import android.widget.EditText;
import android.widget.LinearLayout;
import android.widget.TextView;
import android.window.OnBackInvokedCallback;
import android.window.OnBackInvokedDispatcher;
import java.io.File;
import java.io.FileOutputStream;
import org.json.JSONObject;

/** NativeActivity with a UI-thread InputConnection for multistage IMEs. */
public class GpuiInputActivity extends NativeActivity {
    private InputProxy input;
    private Dialog signInDialog;
    private WebView signInWebView;
    private WebView syncWebView;
    private boolean syncWebViewReady = false;
    private String pendingSyncJs = null;
    private String signInMode = "";
    private boolean signInReported = false;
    private int safeTopPx = 0;
    private int safeBottomPx = 0;
    private final Handler actionHandler = new Handler(Looper.getMainLooper());
    private final Runnable actionPoller = new Runnable() {
        @Override public void run() {
            int action = nativeTakeAction();
            if (action == 1) {
                android.util.Log.i("rusty-teams-android", "actionPoller: opening personal sign-in");
                showSignInWebView("https://teams.live.com/v2/", "personal");
            } else if (action == 2) {
                android.util.Log.i("rusty-teams-android", "actionPoller: opening work sign-in");
                showSignInWebView("https://teams.cloud.microsoft/", "work");
            } else if (action == 3) {
                android.util.Log.i("rusty-teams-android", "actionPoller: clearing sign-in session");
                clearSignInSession();
            } else if (action == 4) {
                runSyncJs(buildSyncChatsJs());
            } else if (action == 5) {
                String convId = nativeGetSyncArg();
                if (convId != null && !convId.isEmpty()) {
                    runSyncJs(buildSyncMessagesJs(convId));
                }
            } else if (action == 6) {
                String payload = nativeGetSyncArg();
                if (payload != null && !payload.isEmpty()) {
                    runSyncJs(buildSendMessageJs(payload));
                }
            } else if (action == 7) {
                String payload = nativeGetSyncArg();
                if (payload != null && !payload.isEmpty()) {
                    runSyncJs(buildRequestActionJs(payload, true));
                }
            } else if (action == 8) {
                String payload = nativeGetSyncArg();
                if (payload != null && !payload.isEmpty()) {
                    runSyncJs(buildRequestActionJs(payload, false));
                }
            } else if (action == 9) {
                runSyncJs(buildSyncActivityJs());
            } else if (action == 10) {
                runSyncJs(buildGetReadReceiptsJs());
            } else if (action == 11) {
                String arg = nativeGetSyncArg();
                if (arg != null && !arg.isEmpty()) {
                    runSyncJs(buildSetReadReceiptsJs("true".equals(arg)));
                }
            } else if (action == 12) {
                String url = nativeGetSyncArg();
                if (url != null && (url.startsWith("https://") || url.startsWith("http://"))) {
                    try {
                        android.content.Intent intent = new android.content.Intent(
                                android.content.Intent.ACTION_VIEW, android.net.Uri.parse(url));
                        intent.addFlags(android.content.Intent.FLAG_ACTIVITY_NEW_TASK);
                        startActivity(intent);
                    } catch (Exception e) {
                        android.util.Log.w("rusty-teams-android", "openUrl failed: " + e);
                    }
                }
            }
            actionHandler.postDelayed(this, 100);
        }
    };

    @Override protected void onCreate(Bundle state) {
        // NativeActivity's dlopen alone does not register JNI native methods.
        try {
            String library = getPackageManager().getActivityInfo(getComponentName(),
                    PackageManager.GET_META_DATA).metaData.getString("android.app.lib_name");
            if (library != null) System.loadLibrary(library);
        } catch (PackageManager.NameNotFoundException error) {
            throw new IllegalStateException(error);
        }
        super.onCreate(state);
        nativeSetDataDir(getFilesDir().getAbsolutePath());
        final float density = Math.max(1f, getResources().getDisplayMetrics().density);
        View decor = getWindow().getDecorView();
        decor.setOnApplyWindowInsetsListener((view, insets) -> {
            if (Build.VERSION.SDK_INT >= 30) {
                Insets bars = insets.getInsets(
                        WindowInsets.Type.systemBars() | WindowInsets.Type.displayCutout());
                Insets ime = insets.getInsets(WindowInsets.Type.ime());
                safeTopPx = bars.top;
                safeBottomPx = bars.bottom;
                nativeSetSafeInsets(bars.top / density, bars.bottom / density, ime.bottom / density);
            } else {
                safeTopPx = insets.getSystemWindowInsetTop();
                safeBottomPx = insets.getSystemWindowInsetBottom();
                nativeSetSafeInsets(safeTopPx / density, safeBottomPx / density, 0f);
            }
            return view.onApplyWindowInsets(insets);
        });
        decor.requestApplyInsets();
        if (Build.VERSION.SDK_INT >= 33) {
            getOnBackInvokedDispatcher().registerOnBackInvokedCallback(
                    OnBackInvokedDispatcher.PRIORITY_OVERLAY,
                    this::handleBackGesture);
        }
    }

    @Override protected void onResume() {
        super.onResume();
        actionHandler.removeCallbacks(actionPoller);
        actionHandler.postDelayed(actionPoller, 100);
    }

    @Override protected void onPause() {
        actionHandler.removeCallbacks(actionPoller);
        super.onPause();
    }

    private boolean consumeWebViewBack() {
        if (signInDialog != null && signInDialog.isShowing()) {
            if (signInWebView != null && signInWebView.canGoBack()) {
                signInWebView.goBack();
            } else {
                closeSignInWebView();
            }
            return true;
        }
        return false;
    }

    private void handleBackGesture() {
        if (consumeWebViewBack()) return;
        if (!nativeOnBackPressed()) {
            moveTaskToBack(true);
        }
    }

    @Override public void onBackPressed() {
        if (consumeWebViewBack()) return;
        if (!nativeOnBackPressed()) {
            super.onBackPressed();
        }
    }

    private void showSignInWebView(String startUrl, String mode) {
        runOnUiThread(() -> {
            closeSignInWebView();
            signInMode = mode;
            signInReported = false;

            float density = Math.max(1f, getResources().getDisplayMetrics().density);
            LinearLayout container = new LinearLayout(this);
            container.setOrientation(LinearLayout.VERTICAL);
            container.setBackgroundColor(Color.parseColor("#161618"));
            container.setPadding(0, safeTopPx, 0, safeBottomPx);

            LinearLayout bar = new LinearLayout(this);
            bar.setOrientation(LinearLayout.HORIZONTAL);
            bar.setGravity(Gravity.CENTER_VERTICAL);
            bar.setBackgroundColor(Color.parseColor("#1F1F22"));
            int padH = Math.round(14 * density);
            int padV = Math.round(8 * density);
            bar.setPadding(padH, padV, padH, padV);

            TextView title = new TextView(this);
            title.setText("personal".equals(mode)
                    ? "Sign in · Personal (Teams Free)"
                    : "Sign in · Work / School");
            title.setTextColor(Color.parseColor("#F2F2F5"));
            title.setTextSize(15f);
            LinearLayout.LayoutParams titleParams = new LinearLayout.LayoutParams(
                    0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f);
            bar.addView(title, titleParams);

            Button closeBtn = new Button(this);
            closeBtn.setText("Close");
            closeBtn.setAllCaps(false);
            closeBtn.setTextColor(Color.parseColor("#FFFFFF"));
            closeBtn.setBackgroundColor(Color.parseColor("#3A261A"));
            closeBtn.setOnClickListener(v -> closeSignInWebView());
            bar.addView(closeBtn);

            WebView webView = new WebView(this);
            WebSettings settings = webView.getSettings();
            settings.setJavaScriptEnabled(true);
            settings.setDomStorageEnabled(true);
            settings.setDatabaseEnabled(true);
            settings.setUseWideViewPort(true);
            settings.setLoadWithOverviewMode(true);
            settings.setSupportZoom(true);
            settings.setBuiltInZoomControls(true);
            settings.setDisplayZoomControls(false);
            // Teams web rejects mobile/Android UAs with a "Download the mobile app" wall.
            // Use a desktop Chrome UA so both personal and work sign-in render cleanly.
            String defaultUa = settings.getUserAgentString();
            String chromeVersion = "131.0.0.0";
            int chromeIdx = defaultUa.indexOf("Chrome/");
            if (chromeIdx >= 0) {
                int endIdx = defaultUa.indexOf(' ', chromeIdx);
                if (endIdx < 0) endIdx = defaultUa.length();
                chromeVersion = defaultUa.substring(chromeIdx + 7, endIdx);
            }
            settings.setUserAgentString(
                    "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/"
                    + chromeVersion + " Safari/537.36");
            CookieManager.getInstance().setAcceptCookie(true);
            CookieManager.getInstance().setAcceptThirdPartyCookies(webView, true);

            webView.setWebViewClient(new WebViewClient() {
                @Override public boolean shouldOverrideUrlLoading(
                        WebView view, WebResourceRequest request) {
                    Uri uri = request.getUrl();
                    String scheme = uri.getScheme();
                    return !("https".equalsIgnoreCase(scheme) || "http".equalsIgnoreCase(scheme));
                }

                @Override public void onPageFinished(WebView view, String url) {
                    if (url == null || signInReported) return;
                    Uri uri = Uri.parse(url);
                    String host = uri.getHost() == null ? "" : uri.getHost().toLowerCase();
                    boolean isTeamsHost = host.equals("teams.live.com")
                            || host.endsWith(".teams.live.com")
                            || host.equals("teams.cloud.microsoft")
                            || host.endsWith(".teams.cloud.microsoft")
                            || host.equals("teams.microsoft.com");
                    if (!isTeamsHost) return;
                    // Only accept a real signed-in MSAL account record (with username/homeAccountId).
                    // Never match bare "msal" key names (Teams writes msal.version before login),
                    // and never read or log access/refresh token values.
                    view.evaluateJavascript(
                            "(function(){try{"
                            + "for(var i=0;i<localStorage.length;i++){"
                            + "var k=localStorage.key(i);"
                            + "if(!k)continue;"
                            + "var v=localStorage.getItem(k);"
                            + "if(!v||v[0]!=='{')continue;"
                            + "try{var o=JSON.parse(v);"
                            + "if(o&&o.homeAccountId&&o.username){"
                            + "var name=(o.name&&o.name.trim())?o.name.trim():'';"
                            + "var user=String(o.username).trim();"
                            + "if(user)return name&&name!==user?(name+' ('+user+')'):user;"
                            + "}}catch(e){}}"
                            + "return '';"
                            + "}catch(e){return '';}})()",
                            result -> {
                                String label = "";
                                if (result != null && result.length() >= 2
                                        && result.startsWith("\"") && result.endsWith("\"")) {
                                    label = result.substring(1, result.length() - 1)
                                            .replace("\\\"", "\"")
                                            .replace("\\\\", "\\")
                                            .trim();
                                }
                                if (!label.isEmpty() && !signInReported) {
                                    signInReported = true;
                                    CookieManager.getInstance().flush();
                                    nativeOnSignInResult(signInMode, true, host, label);
                                    title.setText("Connected · " + label);
                                    actionHandler.postDelayed(
                                            GpuiInputActivity.this::closeSignInWebView, 900);
                                }
                            });
                }
            });

            container.addView(bar, new LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
            container.addView(webView, new LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f));

            Dialog dialog = new Dialog(this, android.R.style.Theme_DeviceDefault_NoActionBar);
            dialog.setContentView(container, new ViewGroup.LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT));
            dialog.setOnKeyListener((d, keyCode, event) -> {
                if (keyCode == KeyEvent.KEYCODE_BACK && event.getAction() == KeyEvent.ACTION_UP) {
                    if (signInWebView != null && signInWebView.canGoBack()) {
                        signInWebView.goBack();
                    } else {
                        closeSignInWebView();
                    }
                    return true;
                }
                return false;
            });
            dialog.setOnDismissListener(d -> {
                if (signInWebView != null) {
                    signInWebView.stopLoading();
                    signInWebView.destroy();
                    signInWebView = null;
                }
                signInDialog = null;
            });
            if (dialog.getWindow() != null) {
                dialog.getWindow().setLayout(
                        ViewGroup.LayoutParams.MATCH_PARENT,
                        ViewGroup.LayoutParams.MATCH_PARENT);
                dialog.getWindow().setSoftInputMode(
                        android.view.WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE);
            }

            signInDialog = dialog;
            signInWebView = webView;
            dialog.show();
            webView.loadUrl(startUrl);
            android.util.Log.i("rusty-teams-android", "sign-in dialog shown for " + mode);
        });
    }

    private void closeSignInWebView() {
        runOnUiThread(() -> {
            if (signInDialog != null) {
                Dialog d = signInDialog;
                signInDialog = null;
                if (d.isShowing()) d.dismiss();
            } else if (signInWebView != null) {
                signInWebView.stopLoading();
                signInWebView.destroy();
                signInWebView = null;
            }
        });
    }

    private void clearSignInSession() {
        runOnUiThread(() -> {
            closeSignInWebView();
            if (syncWebView != null) {
                syncWebView.stopLoading();
                syncWebView.destroy();
                syncWebView = null;
                syncWebViewReady = false;
                pendingSyncJs = null;
            }
            CookieManager.getInstance().removeAllCookies(null);
            CookieManager.getInstance().flush();
            WebStorage.getInstance().deleteAllData();
        });
    }

    private void applyDesktopWebSettings(WebView webView) {
        WebSettings settings = webView.getSettings();
        settings.setJavaScriptEnabled(true);
        settings.setDomStorageEnabled(true);
        settings.setDatabaseEnabled(true);
        String defaultUa = settings.getUserAgentString();
        String chromeVersion = "131.0.0.0";
        int chromeIdx = defaultUa.indexOf("Chrome/");
        if (chromeIdx >= 0) {
            int endIdx = defaultUa.indexOf(' ', chromeIdx);
            if (endIdx < 0) endIdx = defaultUa.length();
            chromeVersion = defaultUa.substring(chromeIdx + 7, endIdx);
        }
        settings.setUserAgentString(
                "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/"
                + chromeVersion + " Safari/537.36");
        CookieManager.getInstance().setAcceptCookie(true);
        CookieManager.getInstance().setAcceptThirdPartyCookies(webView, true);
    }

    private void ensureSyncWebView() {
        if (syncWebView != null) return;
        syncWebView = new WebView(this);
        syncWebViewReady = false;
        applyDesktopWebSettings(syncWebView);
        syncWebView.addJavascriptInterface(new RustyBridge(), "RustyBridge");
        syncWebView.setWebViewClient(new WebViewClient() {
            @Override public void onPageFinished(WebView view, String url) {
                if (url != null && url.contains("teams.live.com")) {
                    syncWebViewReady = true;
                    if (pendingSyncJs != null) {
                        String js = pendingSyncJs;
                        pendingSyncJs = null;
                        view.evaluateJavascript(js, null);
                    }
                }
            }
        });
        // Load lightweight same-origin page on teams.live.com so localStorage & cookies are live.
        syncWebView.loadUrl("https://teams.live.com/v2/");
    }

    private void runSyncJs(String js) {
        runOnUiThread(() -> {
            ensureSyncWebView();
            if (syncWebViewReady && syncWebView != null) {
                syncWebView.evaluateJavascript(js, null);
            } else {
                pendingSyncJs = js;
            }
        });
    }

    private static String skypeHelperJs() {
        return "function __findBearer(re){"
                + "let bearer=null,bestExp=0;"
                + "for(let i=0;i<localStorage.length;i++){"
                + "const k=localStorage.key(i)||'';"
                + "const v=localStorage.getItem(k)||'';"
                + "if(v[0]!=='{')continue;"
                + "try{const o=JSON.parse(v);"
                + "if(o.credentialType==='AccessToken'&&o.secret&&re.test(o.target||'')){"
                + "const exp=Number(o.expiresOn)*1000;"
                + "if(exp>Date.now()&&exp>bestExp){bestExp=exp;bearer=o.secret;}"
                + "}}catch(e){}}"
                + "return bearer;}"
                + "function __decodeSelfId(jwt){try{const p=jwt.split('.')[1];if(!p)return '';const b=atob(p.replace(/-/g,'+').replace(/_/g,'/'));const o=JSON.parse(b);return String(o.skypeid||o.oid||o.sub||'');}catch(e){return '';}}"
                + "async function __getSkype(){"
                + "const c=window.__rtSkype=window.__rtSkype||{};"
                + "if(c.token&&c.exp>Date.now()+60000)return c.token;"
                + "const bearer=__findBearer(/auth\\.fl\\.teams/i);"
                + "if(!bearer)throw new Error('No auth token on teams.live.com — please sign in again');"
                + "const r=await fetch('https://teams.live.com/api/auth/v2.0/authz/consumer',{"
                + "method:'POST',credentials:'include',"
                + "headers:{Authorization:'Bearer '+bearer,'Content-Type':'application/json','x-ms-client-type':'desktop','x-ms-client-version':'27/24010100000'},"
                + "body:'{}'});"
                + "if(!r.ok)throw new Error('authz HTTP '+r.status);"
                + "const j=await r.json();"
                + "const t=j&&j.skypeToken&&j.skypeToken.skypetoken;"
                + "if(!t)throw new Error('authz missing skypetoken');"
                + "const ups=(j.regionGtms&&(j.regionGtms.presenceUPS||j.regionGtms.unifiedPresence))||'';"
                + "c.token=t;c.selfId=__decodeSelfId(t);c.presence=ups;c.exp=Date.now()+Number((j.skypeToken&&j.skypeToken.expiresIn)||3600)*1000;"
                + "return t;}"
                + "async function __blobToBase64(blob){return new Promise((res,rej)=>{const fr=new FileReader();fr.onload=()=>{const s=String(fr.result||'');const i=s.indexOf(',');res(i>=0?s.slice(i+1):'');};fr.onerror=rej;fr.readAsDataURL(blob);});}"
                + "async function __ensureImageCookie(t){const c=window.__rtSkype=window.__rtSkype||{};if(c.imgExp&&c.imgExp>Date.now()+60000)return true;const mb=__findBearer(/mtsvc\\.fl\\.teams/i);if(!mb)return false;try{const res=await fetch('https://teams.live.com/api/mt/beta/imageauth/cookie',{method:'POST',credentials:'include',headers:{Authorization:'Bearer '+mb,'X-Skypetoken':t,'x-ms-client-type':'web'}});if(!res.ok)return false;c.imgExp=Date.now()+1800000;return true;}catch(e){return false;}}"
                + "function __safeKey(s){let h=2166136261;for(let i=0;i<s.length;i++){h^=s.charCodeAt(i);h=Math.imul(h,16777619);}return (h>>>0).toString(16);}"
                + "function __stripHtml(s){if(!s)return '';return String(s).replace(/<[^>]+>/g,' ').replace(/&nbsp;/g,' ').replace(/&amp;/g,'&').replace(/&lt;/g,'<').replace(/&gt;/g,'>').replace(/&quot;/g,'\"').replace(/&#39;/g,\"'\").replace(/\\s+/g,' ').trim();}"
                + "function __fmtTime(ts){if(!ts)return '';const d=new Date(ts);if(isNaN(d.getTime()))return '';const now=new Date();if(d.toDateString()===now.toDateString()){return d.toLocaleTimeString([],{hour:'numeric',minute:'2-digit'});}return d.toLocaleDateString([],{month:'short',day:'numeric'});}";
    }

    private String buildSyncChatsJs() {
        return "(async function(){try{" + skypeHelperJs()
                + "const t=await __getSkype();"
                + "const headers={Authentication:'skypetoken='+t,'X-Skypetoken':t,'ms-ic3-product':'tfl','ms-ic3-additional-product':'Sfl'};"
                + "let myId='',myName='';"
                + "for(let i=0;i<localStorage.length;i++){const v=localStorage.getItem(localStorage.key(i)||'')||'';if(v[0]==='{'){try{const o=JSON.parse(v);if(o.homeAccountId&&o.localAccountId){myId=String(o.localAccountId);myName=String(o.name||'').trim();break;}}catch(e){}}}"
                // Fetch CSA updates (exact sidebar chat set), CSA folders (Favorites), and chatsvc conversations in parallel.
                + "const [convRes,csaRes,folRes]=await Promise.allSettled(["
                + "fetch('https://teams.live.com/api/chatsvc/consumer/v1/users/ME/conversations?view=msnp24Equivalent&pageSize=60&startTime=0',{credentials:'include',headers}),"
                + "fetch('https://teams.live.com/api/csa/api/v3/teams/users/me/updates?syncToken=0',{credentials:'include',headers}),"
                + "fetch('https://teams.live.com/api/csa/api/v1/teams/users/me/conversationFolders?supportsAdditionalSystemGeneratedFolders=true&supportsSliceItems=true',{credentials:'include',headers})"
                + "]);"
                + "if(convRes.status!=='fulfilled'||!convRes.value.ok)throw new Error('conversations HTTP '+(convRes.status==='fulfilled'?convRes.value.status:'err'));"
                + "const convData=await convRes.value.json();"
                + "const convMap=new Map();for(const c of (convData.conversations||[])){if(c&&c.id)convMap.set(String(c.id),c);}"
                + "const csaIds=new Set();const csaMeta=new Map();"
                + "if(csaRes.status==='fulfilled'&&csaRes.value.ok){try{const csa=await csaRes.value.json();"
                + "for(const ch of (csa.chats||[])){if(!ch||!ch.id)continue;const id=String(ch.id);"
                + "if(ch.isDeleted===true||ch.isHidden===true||ch.hidden===true)continue;"
                + "csaIds.add(id);csaMeta.set(id,ch);}}catch(e){}}"
                + "const favIds=new Set();"
                + "if(folRes.status==='fulfilled'&&folRes.value.ok){try{const fd=await folRes.value.json();"
                + "for(const f of (fd.conversationFolders||[])){const ft=String(f.folderType||'').toLowerCase();const fn=String(f.name||'').toLowerCase();"
                + "if(ft==='favorites'||ft==='pinned'||fn==='favorites'){"
                + "for(const item of (f.conversationFolderItems||f.items||[])){const cid=item&&(item.conversationId||item.id||item);if(cid)favIds.add(String(cid));}"
                + "}}}catch(e){}}"
                + "const skipTypes=new Set(['StreamOfNotifications','StreamOfCallLogs','StreamOfAnnotations','StreamOfThreads','Drafts']);"
                + "const skipThreadTypes=new Set(['streamofnotifications','streamofcalllogs','streamofbookmarks','streamofannotations','streamofthreads']);"
                // Always start from conversations (on personal Teams Free, CSA updates only lists meetings, not 1:1/group chats).
                + "const ids=Array.from(convMap.keys());"
                + "const raw=ids.map(id=>({id,c:convMap.get(id)||{},ch:csaMeta.get(id)||{}})).filter(({id,c,ch})=>{"
                + "if(id.startsWith('48:')&&id!=='48:notes')return false;"
                + "const tp=c.threadProperties||{};const pr=c.properties||{};const lm=c.lastMessage||{};"
                + "const ptt=String(tp.productThreadType||'');"
                + "const tt=String(tp.threadType||'').toLowerCase();"
                + "if(skipTypes.has(ptt)||skipThreadTypes.has(tt))return false;"
                + "if(pr.hidden==='true'||pr.isdeleted==='true'||tp.isDeleted==='true')return false;"
                + "if(pr.ishidden==='true'||pr.chatdelete==='true')return false;"
                + "if(ch.isDeleted===true||ch.isHidden===true)return false;"
                // Hide empty threads (like removed/unused groups) unless explicitly favorited.
                + "if(!lm.id&&!favIds.has(id)&&id!=='48:notes')return false;"
                // Hide stale meeting-invite-only threads with no real chat messages.
                + "const lmPlain=__stripHtml(lm.content||'');"
                + "if(tt==='meeting'&&(!ptt||lmPlain.startsWith('Your meeting is created.')))return false;"
                + "return true;"
                + "});"
                + "const skypeSelf=(window.__rtSkype&&window.__rtSkype.selfId)||'';"
                + "const list=raw.map(({id,c,ch})=>{"
                + "const tp=c.threadProperties||{};const pr=c.properties||{};const lm=c.lastMessage||{};"
                + "const mp=c.memberProperties||{};let rel=mp.relationshipState||{};if(typeof rel==='string'){try{rel=JSON.parse(rel);}catch(e){rel={};}}"
                + "const request=!!rel.inQuarantine;"
                + "const ptt=String(tp.productThreadType||'');"
                + "const tt=String(tp.threadType||'').toLowerCase();"
                + "const meeting=(tt==='meeting');"
                + "const isSelfNote=(id==='48:notes');"
                + "let favorite=favIds.has(id)||isSelfNote;"
                + "let title=String(tp.topic||ch.title||'').trim();"
                + "if(isSelfNote)title=myName?(myName+' (You)'):'Notes (You)';"
                + "const lmSender=String(lm.imdisplayname||'').trim();"
                + "const lmFrom=String(lm.from||'');"
                + "const lmIsSelf=!!((skypeSelf&&lmFrom.indexOf(skypeSelf)>=0)||(myId&&lmFrom.indexOf(myId)>=0));"
                + "if(!title&&lmSender&&!lmIsSelf)title=lmSender;"
                + "let preview=__stripHtml(lm.content||'');"
                + "if(preview&&lmSender&&!isSelfNote){const first=lmSender.split(' ')[0];preview=lmIsSelf?('You: '+preview):(first+': '+preview);}"
                + "if(!preview){const mt=String(lm.messagetype||'');if(mt.indexOf('RichText')>=0)preview='Attachment';else if(mt.indexOf('Call')>=0)preview='Call';else preview='';}"
                + "const tsStr=lm.originalarrivaltime||c.version||'';"
                + "const tsMs=Date.parse(tsStr)||0;"
                + "const time=__fmtTime(tsStr);"
                + "const horizonStr=String(pr.consumptionhorizon||'').split(';')[0];"
                + "let unread=false;try{if(lm.id&&horizonStr&&/^\\d+$/.test(String(lm.id))&&/^\\d+$/.test(horizonStr)){unread=BigInt(String(lm.id))>BigInt(horizonStr);}}catch(e){}"
                + "return {id,title,preview,time,unread,favorite,meeting,request,ptt,hasCh:!!pr.consumptionhorizon,tsMs,mris:[],memberCount:-1};"
                + "});"
                + "const unnamed=list.filter(x=>!x.title||x.ptt==='OneToOneChat').slice(0,15);"
                + "const allMris=new Set();"
                + "await Promise.allSettled(unnamed.map(async x=>{"
                + "try{const mr=await fetch('https://teams.live.com/api/chatsvc/consumer/v1/threads/'+encodeURIComponent(x.id)+'/members',{credentials:'include',headers});"
                + "if(!mr.ok)return;const md=await mr.json();const mems=md.members||[];x.memberCount=mems.length;"
                + "const others=mems.filter(m=>{const mid=String(m.id||'');return mid&&!(myId&&mid.indexOf(myId)>=0);});"
                + "if(others.length===0&&mems.length<=1){if(!x.title){if(x.ptt==='Chat')x.title='Just me';else{x.favorite=true;x.title=myName?(myName+' (You)'):'You';}}return;}"
                + "for(const m of others){const nm=String(m.friendlyName||'').trim();if(!x.title&&nm)x.title=nm;x.mris.push(String(m.id));allMris.add(String(m.id));}"
                + "}catch(e){}}));"
                + "const nameMap={};const imgUriMap={};"
                + "const mtBearer=__findBearer(/mtsvc\\.fl\\.teams/i);"
                + "if(mtBearer&&allMris.size>0){try{"
                + "const pr=await fetch('https://teams.live.com/api/mt/beta/users/fetch',{method:'POST',credentials:'include',headers:{Authorization:'Bearer '+mtBearer,'X-Skypetoken':t,'Content-Type':'application/json'},body:JSON.stringify(Array.from(allMris))});"
                + "if(pr.ok){const pd=await pr.json();const profiles=Array.isArray(pd)?pd:(pd.value||pd.userProfiles||[]);"
                + "for(const p of profiles){const mri=p.mri||p.id||'';const dn=String(p.displayName||p.name||'').trim();if(mri&&dn)nameMap[mri]=dn;if(mri&&p.imageUri)imgUriMap[mri]=String(p.imageUri);}"
                + "for(const x of unnamed){if(!x.title&&x.mris.length>0){const names=x.mris.map(m=>nameMap[m]).filter(Boolean);if(names.length>0)x.title=names.slice(0,3).join(', ');}}"
                + "}}catch(e){}}"
                // Tune (You), Favorites, and "Just me" matching desktop Teams Web.
                + "const rawSelf=(window.__rtSkype&&window.__rtSkype.selfId)?String(window.__rtSkype.selfId):'';"
                + "const selfNorm=rawSelf.replace(/^8:live:(\\.cid\\.)?/i,'').replace(/^8:/i,'');"
                + "const selfMri=rawSelf.startsWith('8:')?rawSelf:(selfNorm?('8:live:.cid.'+selfNorm):'');"
                + "for(const x of list){"
                + "if(!x.title){if(x.ptt==='Chat'&&x.memberCount<=1)x.title='Just me';else if(x.ptt==='OneToOneChat'&&!x.hasCh){x.favorite=true;x.title=myName?(myName+' (You)'):'You';}else x.title=myName||'Chat';}"
                + "if(x.favorite&&myName&&x.title===myName)x.title=myName+' (You)';"
                + "if((x.mris.length===0&&selfMri&&x.ptt==='OneToOneChat')||(x.favorite&&selfMri&&x.mris.length===0))x.mris.push(selfMri);"
                + "}"
                // Live consumer presence lookup (same shape & headers as crates/chatsvc/src/personal/presence.rs).
                + "const presMap={};const devMap={};"
                + "const presTargets=new Set();for(const x of list){for(const m of x.mris){if(m)presTargets.add(m);}}if(selfMri)presTargets.add(selfMri);"
                + "if(presTargets.size>0){"
                + "const pUrls=['https://presence.teams.live.com/v1/presence/getpresence/','https://noam.presence.teams.live.com/v1/presence/getpresence/','https://emea.presence.teams.live.com/v1/presence/getpresence/','https://apac.presence.teams.live.com/v1/presence/getpresence/'];"
                + "const ups=(window.__rtSkype&&window.__rtSkype.presence)||'';"
                + "if(ups&&ups.indexOf('http')===0){pUrls.unshift(ups.replace(/\\/+$/,'')+'/presence/getpresence/');}"
                + "const pBody=JSON.stringify(Array.from(presTargets).slice(0,30).map(m=>({mri:m})));"
                + "for(const pu of pUrls){try{const pr=await fetch(pu,{method:'POST',credentials:'include',headers:{'X-Skypetoken':t,'x-ms-client-consumer-type':'teams4life','Content-Type':'application/json'},body:pBody});"
                + "if(pr.ok){const arr=await pr.json();if(Array.isArray(arr)){for(const item of arr){const p=item&&item.presence;if(item&&item.mri&&p){const av=String(p.availability||'');if(av&&av!=='PresenceUnknown'){presMap[item.mri]=av;devMap[item.mri]=String(p.deviceType||'');}}}break;}}"
                + "}catch(e){}}}"
                // Fetch profile imageUri first (matching crates/chatsvc/src/personal/media.rs), then download profilepicturev2.
                // Always fetch self avatar into avatarMap[selfMri] so Favorites (You) never misses its photo.
                + "if(selfMri&&!presTargets.has(selfMri))presTargets.add(selfMri);"
                + "const avatarMap={};"
                + "await __ensureImageCookie(t);"
                + "if(presTargets.size>0){const avTargets=Array.from(presTargets).slice(0,12);"
                + "await Promise.allSettled(avTargets.map(async m=>{"
                + "try{const key='av_'+__safeKey(m)+'.png';"
                + "const cached=RustyBridge.existingMediaPath('avatars',key);if(cached){avatarMap[m]=cached;return;}"
                + "if(!imgUriMap[m]){try{const pr=await fetch('https://teams.live.com/api/mt/beta/users/'+encodeURIComponent(m),{credentials:'include',headers:mtBearer?{Authorization:'Bearer '+mtBearer,'X-Skypetoken':t}:{'X-Skypetoken':t}});if(pr.ok){const pj=await pr.json();const iu=(pj&&pj.value&&pj.value.imageUri)||(pj&&pj.imageUri)||'';if(iu)imgUriMap[m]=String(iu);}}catch(e){}}"
                + "const q=imgUriMap[m]?('imageUri='+encodeURIComponent(imgUriMap[m])):'fetchSkypeAvatar=true';"
                + "const url='https://teams.live.com/api/mt/beta/users/'+encodeURIComponent(m)+'/profilepicturev2?size=HR64x64&'+q;"
                + "const ar=await fetch(url,{credentials:'include'});"
                + "if(!ar.ok)return;const ct=String(ar.headers.get('content-type')||'');if(ct.indexOf('image/')<0)return;"
                + "const b64=await __blobToBase64(await ar.blob());if(!b64)return;"
                + "const saved=RustyBridge.saveMediaFile('avatars',key,b64);if(saved)avatarMap[m]=saved;"
                + "}catch(e){}}));}"
                + "const usedAv=new Set();for(const x of list){if(!x.favorite&&x.mris&&x.mris[0]&&avatarMap[x.mris[0]])usedAv.add(avatarMap[x.mris[0]]);}"
                + "const selfAv=avatarMap[selfMri]||Object.values(avatarMap).find(p=>!usedAv.has(p))||'';"
                + "list.sort((a,b)=>{if(a.favorite!==b.favorite)return a.favorite?-1:1;return b.tsMs-a.tsMs;});"
                + "const clean=list.map(x=>{const m=(x.mris&&x.mris[0])||(x.favorite?selfMri:'');const av=avatarMap[m]||(x.favorite?selfAv:'');const pr=presMap[m]||(x.favorite?(presMap[selfMri]||''):'');return {id:x.id,title:x.title,preview:x.preview,time:x.time,unread:x.unread,favorite:x.favorite,meeting:x.meeting,request:x.request,peerMri:(x.mris&&x.mris[0])||'',avatarPath:av,presence:pr,device:devMap[m]||''};});"
                + "RustyBridge.onSyncChats(JSON.stringify(clean));"
                + "}catch(e){RustyBridge.onSyncError(String(e&&e.message||e));}})();";
    }

    private String buildSyncMessagesJs(String convId) {
        String qId = JSONObject.quote(convId);
        return "(async function(){try{" + skypeHelperJs()
                + "const convId=" + qId + ";"
                + "const t=await __getSkype();"
                + "const url='https://teams.live.com/api/chatsvc/consumer/v1/users/ME/conversations/'+encodeURIComponent(convId)+'/messages?view=msnp24Equivalent&pageSize=30';"
                + "const r=await fetch(url,{credentials:'include',headers:{Authentication:'skypetoken='+t,'X-Skypetoken':t}});"
                + "if(!r.ok)throw new Error('messages HTTP '+r.status);"
                + "const data=await r.json();"
                + "let myId='',myName='';"
                + "for(let i=0;i<localStorage.length;i++){const v=localStorage.getItem(localStorage.key(i)||'')||'';if(v[0]==='{'){try{const o=JSON.parse(v);if(o.homeAccountId&&o.localAccountId){myId=String(o.localAccountId);myName=String(o.name||'').trim();break;}}catch(e){}}}"
                + "const skypeSelf=(window.__rtSkype&&window.__rtSkype.selfId)||'';"
                + "await __ensureImageCookie(t);"
                + "const rawMsgs=(data.messages||[]).filter(m=>m&&m.messagetype&&m.messagetype.indexOf('Text')>=0&&!m.properties?.deletetime).reverse();"
                + "const msgs=[];"
                + "for(const m of rawMsgs){"
                + "const sender=String(m.imdisplayname||'').trim();"
                + "const from=String(m.from||'');"
                + "const own=!!((skypeSelf&&from.indexOf(skypeSelf)>=0)||(myId&&from.indexOf(myId)>=0));"
                + "const html=String(m.content||'');"
                + "let text=__stripHtml(html);"
                + "let attachment='';let imagePath='';"
                + "const pr=m.properties||{};"
                + "if(pr.files){try{const fs=typeof pr.files==='string'?JSON.parse(pr.files):pr.files;if(Array.isArray(fs)&&fs.length>0&&fs[0].title){attachment=String(fs[0].title);}}catch(e){}}"
                + "const im=html.match(/<img[^>]+src=[\"']([^\"']+)[\"']/i);"
                + "if(im&&im[1]){const src=im[1].replace(/&amp;/g,'&');if(/^https:\\/\\//i.test(src)){try{"
                + "const ir=await fetch(src,{credentials:'include',headers:{'X-Skypetoken':t}});"
                + "if(ir.ok&&String(ir.headers.get('content-type')||'').indexOf('image/')>=0){"
                + "const b64=await __blobToBase64(await ir.blob());"
                + "if(b64){imagePath=RustyBridge.saveMediaFile('media','img_'+__safeKey(src)+'.png',b64)||'';}"
                + "}}catch(e){}}if(!attachment)attachment='Image';}"
                + "if(text.length>0||imagePath||attachment){msgs.push({id:String(m.id||''),sender:own?'You':(sender||'Unknown'),text:text,time:__fmtTime(m.originalarrivaltime||''),own:own,imagePath:imagePath,attachment:attachment});}"
                + "}"
                + "RustyBridge.onSyncMessages(convId,JSON.stringify(msgs));"
                + "}catch(e){RustyBridge.onSyncError(String(e&&e.message||e));}})();";
    }

    private String buildSendMessageJs(String payloadJson) {
        String qPayload = JSONObject.quote(payloadJson);
        return "(async function(){try{" + skypeHelperJs()
                + "const p=JSON.parse(" + qPayload + ");"
                + "const t=await __getSkype();"
                + "let myName='';"
                + "for(let i=0;i<localStorage.length;i++){const v=localStorage.getItem(localStorage.key(i)||'')||'';if(v[0]==='{'){try{const o=JSON.parse(v);if(o.homeAccountId&&o.name){myName=String(o.name).trim();break;}}catch(e){}}}"
                + "const url='https://teams.live.com/api/chatsvc/consumer/v1/users/ME/conversations/'+encodeURIComponent(p.conversationId)+'/messages';"
                + "const body={content:p.content,messagetype:'RichText/Html',contenttype:'text',clientmessageid:String(Date.now()),imdisplayname:myName};"
                + "const r=await fetch(url,{method:'POST',credentials:'include',headers:{Authentication:'skypetoken='+t,'X-Skypetoken':t,'Content-Type':'application/json'},body:JSON.stringify(body)});"
                + "if(!r.ok)throw new Error('send HTTP '+r.status);"
                + "RustyBridge.onSendOk(p.conversationId);"
                + "}catch(e){RustyBridge.onSyncError(String(e&&e.message||e));}})();";
    }

    private String buildRequestActionJs(String payloadJson, boolean accept) {
        String qPayload = JSONObject.quote(payloadJson);
        String listName = accept ? "acceptlist" : "blocklist";
        return "(async function(){try{" + skypeHelperJs()
                + "const p=JSON.parse(" + qPayload + ");"
                + "const t=await __getSkype();"
                + "const mb=__findBearer(/mtsvc\\.fl\\.teams/i);"
                + "if(p.peerMri&&mb){"
                + "const r=await fetch('https://teams.live.com/api/mt/beta/userSettings/" + listName + "',{method:'POST',credentials:'include',headers:{Authorization:'Bearer '+mb,'X-Skypetoken':t,'Content-Type':'application/json'},body:JSON.stringify({add:[p.peerMri]})});"
                + "if(!r.ok)throw new Error('request " + listName + " HTTP '+r.status);"
                + "}else if(" + (accept ? "true" : "false") + "&&window.__rtSkype&&window.__rtSkype.selfId){"
                + "const selfMri='8:live:.cid.'+window.__rtSkype.selfId.replace(/^8:live:(\\.cid\\.)?/i,'');"
                + "const r=await fetch('https://teams.live.com/api/chatsvc/consumer/v1/threads/'+encodeURIComponent(p.conversationId)+'/members/'+encodeURIComponent(selfMri),{method:'PUT',credentials:'include',headers:{'X-Skypetoken':t,'Content-Type':'application/json'},body:JSON.stringify({relationshipState:'Accepted'})});"
                + "if(!r.ok)throw new Error('request accept HTTP '+r.status);"
                + "}"
                + "RustyBridge.onRequestDone();"
                + "}catch(e){RustyBridge.onSyncError(String(e&&e.message||e));}})();";
    }

    private String buildSyncActivityJs() {
        return "(async function(){try{" + skypeHelperJs()
                + "const t=await __getSkype();"
                + "const headers={Authentication:'skypetoken='+t,'X-Skypetoken':t,'ms-ic3-product':'tfl','ms-ic3-additional-product':'Sfl'};"
                + "const url='https://teams.live.com/api/chatsvc/consumer/v1/users/ME/conversations/48%3Anotifications/messages?view=msnp24Equivalent&pageSize=30';"
                + "const r=await fetch(url,{credentials:'include',headers});"
                + "if(!r.ok)throw new Error('activity HTTP '+r.status);"
                + "const data=await r.json();"
                + "const items=(data.messages||[]).filter(m=>m&&!m.properties?.deletetime).map(m=>{"
                + "const pr=m.properties||{};let act=pr.activity||{};if(typeof act==='string'){try{act=JSON.parse(act);}catch(e){act={};}}"
                + "const kind=String(act.activityType||'').replace(/([A-Z])/g,' $1').trim();"
                + "const who=String(m.imdisplayname||act.sourceUserImDisplayName||'').trim();"
                + "const topic=String(act.sourceThreadTopic||pr.sourceThreadTopic||'').trim();"
                + "const body=__stripHtml(act.messagePreview||m.content||'');"
                + "let title=who&&kind?(who+' · '+kind):(topic||who||kind||'Activity');"
                + "let detail=body||topic||'';"
                + "return {title:String(title),detail:String(detail),time:__fmtTime(m.originalarrivaltime||''),unread:!(pr.isRead===true||pr.isRead==='true')};"
                + "}).filter(x=>x.title||x.detail);"
                + "RustyBridge.onSyncActivity(JSON.stringify(items));"
                + "}catch(e){RustyBridge.onSyncError(String(e&&e.message||e));}})();";
    }

    private String buildGetReadReceiptsJs() {
        return "(async function(){try{" + skypeHelperJs()
                + "const t=await __getSkype();"
                + "const headers={Authentication:'skypetoken='+t,'X-Skypetoken':t,'ms-ic3-product':'tfl','ms-ic3-additional-product':'Sfl'};"
                + "const r=await fetch('https://teams.live.com/api/chatsvc/consumer/v1/users/ME/properties?name=readReceiptsEnabled',{credentials:'include',headers});"
                + "if(!r.ok)return;"
                + "const data=await r.json();"
                + "const v=data&&data.readReceiptsEnabled;"
                + "if(v!==undefined&&v!==null){RustyBridge.onReadReceipts(String(v).toLowerCase()!=='false');}"
                + "}catch(e){}})();";
    }

    private String buildSetReadReceiptsJs(boolean enabled) {
        String val = enabled ? "true" : "false";
        return "(async function(){try{" + skypeHelperJs()
                + "const t=await __getSkype();"
                + "const headers={'Content-Type':'application/json',Authentication:'skypetoken='+t,'X-Skypetoken':t,'ms-ic3-product':'tfl','ms-ic3-additional-product':'Sfl'};"
                + "const r=await fetch('https://teams.live.com/api/chatsvc/consumer/v1/users/ME/properties?name=readReceiptsEnabled',{method:'PUT',credentials:'include',headers,body:JSON.stringify({readReceiptsEnabled:'" + val + "'})});"
                + "if(!r.ok)throw new Error('readReceipts HTTP '+r.status);"
                + "RustyBridge.onReadReceipts(" + val + ");"
                + "}catch(e){RustyBridge.onSyncError(String(e&&e.message||e));}})();";
    }

    private final class RustyBridge {
        @JavascriptInterface public void onReadReceipts(boolean enabled) {
            nativeOnReadReceipts(enabled ? 1 : 0);
        }
        @JavascriptInterface public void onSyncChats(String json) {
            nativeOnSyncChats(json);
        }
        @JavascriptInterface public void onSyncMessages(String convId, String json) {
            nativeOnSyncMessages(convId, json);
        }
        @JavascriptInterface public void onSyncActivity(String json) {
            nativeOnSyncActivity(json);
        }
        @JavascriptInterface public void onSendOk(String convId) {
            runSyncJs(buildSyncMessagesJs(convId));
        }
        @JavascriptInterface public void onRequestDone() {
            runSyncJs(buildSyncChatsJs());
        }
        @JavascriptInterface public String existingMediaPath(String folder, String filename) {
            try {
                if (filename == null || filename.contains("/") || filename.contains("..")) return "";
                File f = new File(new File(getFilesDir(), folder), filename);
                return (f.exists() && f.length() > 100) ? f.getAbsolutePath() : "";
            } catch (Exception e) {
                return "";
            }
        }
        @JavascriptInterface public String saveMediaFile(String folder, String filename, String base64) {
            try {
                if (filename == null || filename.contains("/") || filename.contains("..")) return "";
                File dir = new File(getFilesDir(), folder);
                if (!dir.exists() && !dir.mkdirs()) return "";
                File out = new File(dir, filename);
                byte[] bytes = Base64.decode(base64, Base64.DEFAULT);
                if (bytes.length == 0 || bytes.length > 5_000_000) return "";
                try (FileOutputStream fos = new FileOutputStream(out)) {
                    fos.write(bytes);
                }
                return out.getAbsolutePath();
            } catch (Exception e) {
                return "";
            }
        }
        @JavascriptInterface public void onSyncError(String message) {
            android.util.Log.w("rusty-teams-android", "sync error: " + message);
            nativeOnSyncError(message);
        }
    }

    public void gpuiShowKeyboard(int keyboardType, long session) {
        runOnUiThread(() -> {
            if (input == null) {
                input = new InputProxy();
                input.setAlpha(0f);
                input.setPadding(0, 0, 0, 0);
                addContentView(input, new ViewGroup.LayoutParams(1, 1));
            }
            input.reset(session);
            int type = InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_FLAG_MULTI_LINE;
            switch (keyboardType) {
                case 1: type = InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_EMAIL_ADDRESS; break;
                case 2: type = InputType.TYPE_CLASS_PHONE; break;
                case 3: type = InputType.TYPE_CLASS_NUMBER; break;
                case 4: type = InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_URI; break;
                case 5: type = InputType.TYPE_CLASS_NUMBER | InputType.TYPE_NUMBER_FLAG_DECIMAL; break;
            }
            input.setInputType(type);
            input.setImeOptions(EditorInfo.IME_FLAG_NO_EXTRACT_UI);
            input.requestFocus();
            InputMethodManager imm = (InputMethodManager) getSystemService(INPUT_METHOD_SERVICE);
            imm.restartInput(input);
            imm.showSoftInput(input, InputMethodManager.SHOW_IMPLICIT);
        });
    }

    public void gpuiHideKeyboard(long session) {
        runOnUiThread(() -> {
            if (input == null) return;
            input.reset(session);
            InputMethodManager imm = (InputMethodManager) getSystemService(INPUT_METHOD_SERVICE);
            imm.hideSoftInputFromWindow(input.getWindowToken(), 0);
            input.clearFocus();
        });
    }

    public void gpuiResetComposition(long session) {
        runOnUiThread(() -> {
            if (input == null) return;
            input.reset(session);
            ((InputMethodManager) getSystemService(INPUT_METHOD_SERVICE)).restartInput(input);
        });
    }

    private final class InputProxy extends EditText {
        private long session;
        private int depth;
        private boolean marked;

        InputProxy() {
            super(GpuiInputActivity.this);
            addTextChangedListener(new TextWatcher() {
                public void beforeTextChanged(CharSequence s, int start, int count, int after) {}
                public void onTextChanged(CharSequence s, int start, int before, int count) {}
                public void afterTextChanged(Editable text) {
                    // Hardware keyboards edit the widget directly, outside its
                    // InputConnection. IME mutations are batched by depth below.
                    if (depth == 0) { depth++; endEdit(); }
                }
            });
        }

        @Override public boolean onKeyDown(int code, KeyEvent event) {
            if (code == KeyEvent.KEYCODE_DEL && getText().length() == 0 && !marked) {
                nativeOnImeText(2, "");
                nativeIme(session, 3, "", 1, 0);
                return true;
            }
            return super.onKeyDown(code, event);
        }

        void reset(long nextSession) {
            depth++;
            getText().clear();
            marked = false;
            session = nextSession;
            depth = 0;
        }

        private void endEdit() {
            if (--depth != 0) return;
            Editable text = getText();
            boolean composing = BaseInputConnection.getComposingSpanStart(text) >= 0;
            if (composing || marked || text.length() > 0) {
                String str = text.toString();
                if (composing) {
                    nativeOnImeText(0, str);
                } else {
                    nativeOnImeText(1, str);
                }
                nativeIme(session, composing ? 0 : 1, str,
                        Math.max(0, Selection.getSelectionStart(text)),
                        Math.max(0, Selection.getSelectionEnd(text)));
                marked = composing;
                if (!composing) {
                    depth++;
                    text.clear();
                    depth--;
                }
            }
        }

        @Override public boolean onKeyPreIme(int code, KeyEvent event) {
            if (code == KeyEvent.KEYCODE_BACK && event.getAction() == KeyEvent.ACTION_UP) {
                nativeIme(session, 5, "", 0, 0);
            }
            return super.onKeyPreIme(code, event);
        }

        @Override public InputConnection onCreateInputConnection(EditorInfo info) {
            InputConnection connection = super.onCreateInputConnection(info);
            if (connection == null) return null;
            final long connectionSession = session;
            return new InputConnectionWrapper(connection, false) {
                @Override public boolean beginBatchEdit() {
                    if (connectionSession != session) return false;
                    depth++;
                    return super.beginBatchEdit();
                }
                @Override public boolean endBatchEdit() {
                    if (connectionSession != session) return false;
                    boolean result = super.endBatchEdit();
                    if (depth > 0) endEdit();
                    return result;
                }
                @Override public boolean setComposingText(CharSequence text, int cursor) {
                    if (connectionSession != session) return false;
                    depth++;
                    try { return super.setComposingText(text, cursor); }
                    finally { endEdit(); }
                }
                @Override public boolean setComposingRegion(int start, int end) {
                    if (connectionSession != session) return false;
                    depth++;
                    try { return super.setComposingRegion(start, end); }
                    finally { endEdit(); }
                }
                @Override public boolean finishComposingText() {
                    if (connectionSession != session) return false;
                    depth++;
                    try { return super.finishComposingText(); }
                    finally { endEdit(); }
                }
                @Override public boolean commitText(CharSequence text, int cursor) {
                    if (connectionSession != session) return false;
                    depth++;
                    try { return super.commitText(text, cursor); }
                    finally { endEdit(); }
                }
                @Override public boolean setSelection(int start, int end) {
                    if (connectionSession != session) return false;
                    depth++;
                    try { return super.setSelection(start, end); }
                    finally { endEdit(); }
                }
                @Override public boolean deleteSurroundingText(int before, int after) {
                    if (connectionSession != session) return false;
                    if (getText().length() == 0 && !marked) {
                        nativeOnImeText(2, "");
                        nativeIme(session, 2, "", before, after);
                        return true;
                    }
                    depth++;
                    try { return super.deleteSurroundingText(before, after); }
                    finally { endEdit(); }
                }
                @Override public boolean deleteSurroundingTextInCodePoints(int before, int after) {
                    if (connectionSession != session) return false;
                    if (getText().length() == 0 && !marked) {
                        nativeOnImeText(2, "");
                        nativeIme(session, 3, "", before, after);
                        return true;
                    }
                    depth++;
                    try { return super.deleteSurroundingTextInCodePoints(before, after); }
                    finally { endEdit(); }
                }
                @Override public boolean sendKeyEvent(KeyEvent event) {
                    if (connectionSession != session) return false;
                    if (event.getKeyCode() == KeyEvent.KEYCODE_DEL) {
                        if (event.getAction() == KeyEvent.ACTION_DOWN) deleteSurroundingText(1, 0);
                        return true;
                    }
                    if (event.getKeyCode() == KeyEvent.KEYCODE_ENTER) {
                        if (event.getAction() == KeyEvent.ACTION_DOWN) nativeOnImeText(3, "");
                        return true;
                    }
                    return super.sendKeyEvent(event);
                }
                @Override public boolean performEditorAction(int action) {
                    if (connectionSession != session) return false;
                    if (action == EditorInfo.IME_ACTION_DONE || action == EditorInfo.IME_ACTION_SEND) {
                        finishComposingText();
                        nativeOnImeText(3, "");
                        nativeIme(session, 4, "", 0, 0);
                        return true;
                    }
                    return commitText("\n", 1);
                }
            };
        }
    }

    private static native void nativeIme(long session, int kind, String text, int start, int end);
    private static native void nativeOnImeText(int kind, String text);
    private static native boolean nativeOnBackPressed();
    private static native void nativeSetSafeInsets(float topDp, float bottomDp, float imeDp);
    private static native void nativeSetDataDir(String path);
    private static native int nativeTakeAction();
    private static native void nativeOnSignInResult(String mode, boolean ok, String host, String label);
    private static native String nativeGetSyncArg();
    private static native void nativeOnSyncChats(String json);
    private static native void nativeOnSyncMessages(String convId, String json);
    private static native void nativeOnSyncActivity(String json);
    private static native void nativeOnReadReceipts(int enabled);
    private static native void nativeOnSyncError(String message);
    private static native void nativeRequestRefresh();
}
